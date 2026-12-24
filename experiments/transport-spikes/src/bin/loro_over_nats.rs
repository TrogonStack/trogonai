//! Spike 2: loro CRDT docs, with NATS JetStream as the transport and the log.
//!
//! - Each peer holds a `LoroDoc`. A local edit is exported as a delta ("updates since the version
//!   I last pushed") and published to the subject `doc.notes`. The stream DOC stores every delta.
//! - Sync = import every stream message after the last one seen. Import is idempotent,
//!   so delivering a delta twice is harmless.
//! - "Offline" = no pushing and no pulling. Both peers edit the same text concurrently,
//!   then reconnect.
//! - A late joiner rebuilds the doc by replaying the stream.
//! - The same concurrent write against KV with CAS, for contrast.

use anyhow::Result;
use async_nats::jetstream::{self, kv, stream};
use loro::{ExportMode, LoroDoc, VersionVector};
use transport_spikes::{EmbeddedNats, ServerSpec};

struct Peer {
    name: &'static str,
    doc: LoroDoc,
    js: jetstream::Context,
    pushed: VersionVector,
    seen_seq: u64,
}

impl Peer {
    fn new(name: &'static str, peer_id: u64, js: jetstream::Context) -> Result<Self> {
        let doc = LoroDoc::new();
        doc.set_peer_id(peer_id)?;
        Ok(Self {
            name,
            doc,
            js,
            pushed: VersionVector::default(),
            seen_seq: 0,
        })
    }

    fn insert(&self, pos: usize, s: &str) -> Result<()> {
        self.doc.get_text("body").insert(pos, s)?;
        self.doc.commit();
        Ok(())
    }

    fn append(&self, s: &str) -> Result<()> {
        let t = self.doc.get_text("body");
        t.insert(t.len_unicode(), s)?;
        self.doc.commit();
        Ok(())
    }

    fn text(&self) -> String {
        self.doc.get_text("body").to_string()
    }

    /// Publish everything this peer has that it hasn't pushed yet, as one delta.
    async fn push(&mut self) -> Result<usize> {
        let vv = self.doc.oplog_vv();
        if vv == self.pushed {
            return Ok(0);
        }
        let delta = self.doc.export(ExportMode::updates(&self.pushed))?;
        let n = delta.len();
        self.js.publish("doc.notes", delta.into()).await?.await?;
        self.pushed = vv;
        Ok(n)
    }

    /// Import every stream message after the last one seen.
    async fn pull(&mut self) -> Result<u64> {
        let s = self.js.get_stream("DOC").await?;
        let last = s.get_info().await?.state.last_sequence;
        let mut n = 0;
        while self.seen_seq < last {
            self.seen_seq += 1;
            let m = s.get_raw_message(self.seen_seq).await?;
            self.doc.import(&m.payload)?;
            // Whatever is in the stream counts as pushed, ours or not. Local edits not
            // published yet stay outside `pushed`, so the next push still sends them.
            let meta = LoroDoc::decode_import_blob_meta(&m.payload, false)?;
            self.pushed.merge(&meta.partial_end_vv);
            n += 1;
        }
        Ok(n)
    }

    fn show(&self) {
        println!("    {:<5} {:?}", self.name, self.text());
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let server = EmbeddedNats::start(ServerSpec::new("solo", tmp.path())).await?;
    let js = jetstream::new(async_nats::connect(server.url()).await?);
    js.create_stream(stream::Config {
        name: "DOC".into(),
        subjects: vec!["doc.notes".into()],
        ..Default::default()
    })
    .await?;

    let mut a = Peer::new("A", 1, js.clone())?;
    let mut b = Peer::new("B", 2, js.clone())?;

    println!("1. online: A types, B pulls");
    a.insert(0, "Hello")?;
    a.push().await?;
    b.pull().await?;
    a.show();
    b.show();

    println!("\n2. partition: both edit the same text, nothing synced");
    a.append(" world")?; // A: "Hello world"
    b.insert(0, "Big ")?; // B: "Big Hello"
    b.append("!")?; //       B: "Big Hello!"
    a.show();
    b.show();

    println!("\n3. reconnect: each pushes one delta, then pulls");
    let (na, nb) = (a.push().await?, b.push().await?);
    println!("    delta sizes: A {na} B, B {nb} B");
    a.pull().await?;
    b.pull().await?;
    a.show();
    b.show();
    println!("    converged: {}", a.text() == b.text());

    println!("\n4. late joiner C replays the stream");
    let mut c = Peer::new("C", 3, js.clone())?;
    let n = c.pull().await?;
    c.show();
    let snap = a.doc.export(ExportMode::Snapshot)?;
    println!(
        "    replayed {n} deltas; a snapshot to store in KV/object store would be {} B",
        snap.len()
    );

    println!("\n5. edit, then pull *before* pushing: the edit must still go out");
    b.append(" (B)")?;
    b.pull().await?; // nothing new in the stream, but must not mark B's edit as pushed
    let nb = b.push().await?;
    a.pull().await?;
    a.show();
    b.show();
    println!(
        "    B pushed {nb} B after pulling; converged: {}",
        a.text() == b.text()
    );

    println!("\n6. contrast: the same concurrent write against KV with CAS");
    let store = js
        .create_key_value(kv::Config {
            bucket: "NOTES".into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let rev = store.put("body", "Hello".into()).await?;
    let ra = store.update("body", "Hello world".into(), rev).await;
    let rb = store.update("body", "Big Hello!".into(), rev).await;
    println!(
        "    A update(rev {rev}) -> {:?}",
        ra.map(|r| format!("ok, rev {r}"))
    );
    println!(
        "    B update(rev {rev}) -> {:?}",
        rb.map(|r| format!("ok, rev {r}")).map_err(|e| e.kind())
    );
    println!("    KV picks one winner, and the loser has to re-read and redo its edit.");
    Ok(())
}
