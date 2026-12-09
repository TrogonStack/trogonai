//! The peer service for `experiments/harness-benchmarks/delegation-replay`:
//! serves two harness sessions, `pricing` (alice) and `checkout` (bob), over a
//! NATS broker until `$REPLAY_PEER_DIR/stop` exists. Ignored, because it only
//! runs when that suite starts it.
//!
//! Message intake runs every 250ms here, standing in for the service-owned
//! scheduler that does not exist yet. On start it writes `ready.json` with each
//! session's peer id and the environment its `trogon-peer-mcp` needs.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogon_peer::{EnrollmentIdentity, InstallationId, MessageId, NativeSessionId, PeerId, TrustedPeerOwner};
use trogon_peer_nats::peer::{PeerJetStreamStore, PeerStorageBudget, PeerStoreConfig};
use trogon_peer_nats::test_support::{
    application,
    broker::{Broker, TestResult, observed_barrier},
};
use trogon_peer_nats::{PeerAccount, PeerTenant, serve_peer_rpc};
use trogon_peer_service::{WorkLimit, test_support::Fixture};
use trogon_std::env::{ReadEnv, SystemEnv};
use trogonai_proto::peers::state_v1alpha1::PeerState;
use trogonai_proto::peers::v1alpha1 as v1;

async fn history(store: &PeerJetStreamStore, peer: &PeerId) -> TestResult<PeerState> {
    let read = store
        .read_stream_bounded(
            ReadStreamRequest {
                stream_id: peer,
                from: ReadFrom::Beginning,
            },
            4096,
        )
        .await?;
    let mut state = trogon_peer::commands::state::initial_state();
    for event in read.events {
        let event = event
            .decode::<v1::PeerEvent>()?
            .into_decoded()
            .ok_or("unknown peer event")?;
        state = trogon_peer::commands::state::evolve(state, &event)?;
    }
    Ok(state.into())
}

fn grant(fixture: &Fixture, owner: &TrustedPeerOwner, session: &str) -> TestResult<PeerId> {
    let identity = EnrollmentIdentity::new(
        owner.clone(),
        InstallationId::new("install")?,
        NativeSessionId::new(session)?,
    );
    let peer = identity.peer_id().clone();
    fixture
        .policy
        .grants
        .lock()
        .map_err(|_| "grant lock")?
        .insert(peer.to_string(), owner.clone());
    fixture
        .catalog
        .peers
        .lock()
        .map_err(|_| "catalog lock")?
        .push(peer.clone());
    Ok(peer)
}

#[tokio::test]
#[ignore = "started by the delegation replay suite"]
async fn replay_peer_backend() -> TestResult {
    let dir = PathBuf::from(SystemEnv.var_os("REPLAY_PEER_DIR").ok_or("REPLAY_PEER_DIR")?);
    let sessions = SystemEnv
        .var("REPLAY_PEER_SESSIONS")
        .map_err(|_| "REPLAY_PEER_SESSIONS")?;
    let sessions: Vec<(String, String)> = sessions
        .split(',')
        .map(|kv| {
            kv.split_once('=')
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .ok_or("REPLAY_PEER_SESSIONS entries are name=session")
        })
        .collect::<Result<_, _>>()?;
    let broker = Broker::start().await?;
    let (service, _) = broker.connect("service").await?;
    let fixture = Fixture::new().await?;
    fixture.policy.grants.lock().map_err(|_| "grant lock")?.clear();
    fixture.catalog.peers.lock().map_err(|_| "catalog lock")?.clear();
    let owners = [("alice", fixture.alice.clone()), ("bob", fixture.bob.clone())];
    let mut peers = Vec::new();
    let mut agents = serde_json::Map::new();
    for ((name, session), (identity, owner)) in sessions.iter().zip(owners.iter()) {
        let peer = grant(&fixture, owner, session)?;
        agents.insert(
            name.clone(),
            json!({
                "peer_id": peer.to_string(), "session": session, "env": {
                "NATS_URL": broker.server.address(),
                "NATS_CA": broker.server.ca().display().to_string(),
                "NATS_NKEY": format!("file://{}", broker.credential_path(identity)?.display()),
                "PEER_TENANT_ID": "tenant", "PEER_ACCOUNT_MODE": "shared_fixture",
                "PEER_CALLER_ID": identity, "PEER_CONNECTION_ID": "one",
                "PEER_INSTALLATION_ID": "install", "PEER_COLLABORATION_REF": "shared",
                "PEER_DISPLAY_NAME": name, "PEER_AVAILABILITY": "ready"}}),
        );
        peers.push((owner.clone(), peer));
    }
    let store = PeerJetStreamStore::open(
        async_nats::jetstream::new(service.clone()),
        &PeerStoreConfig::new(PeerTenant::new("tenant")?, PeerStorageBudget::new(16_777_216)?),
    )
    .await?;
    let backend = application::compose(store.clone(), &fixture);
    let registration = serve_peer_rpc(
        &service,
        PeerAccount::SharedFixture {
            tenant: PeerTenant::new("tenant")?,
        },
        backend.clone(),
    )
    .await?;
    observed_barrier(&service).await?;
    std::fs::write(dir.join("ready.json.tmp"), serde_json::to_vec_pretty(&agents)?)?;
    std::fs::rename(dir.join("ready.json.tmp"), dir.join("ready.json"))?;
    eprintln!("replay peer backend ready");
    let mut done: BTreeSet<String> = BTreeSet::new();
    let mut log = std::fs::File::create(dir.join("reconcile.log"))?;
    let started = std::time::Instant::now();
    while !dir.join("stop").exists() {
        tokio::time::sleep(Duration::from_millis(250)).await;
        for (owner, peer) in &peers {
            let Ok(state) = history(&store, peer).await else {
                continue;
            };
            for entry in &state.outbox {
                let Some(id) = entry.message.message_id.clone() else {
                    continue;
                };
                let key = format!("{peer}/{id}");
                if done.contains(&key) {
                    continue;
                }
                let result = backend
                    .application()
                    .reconcile(owner, peer, &[MessageId::new(id.clone())?], WorkLimit::new(1)?)
                    .await;
                writeln!(
                    log,
                    "{:.1}s reconcile {key}: {:?}",
                    started.elapsed().as_secs_f32(),
                    result.as_ref().map_err(|e| e.to_string())
                )?;
                if result.is_ok() {
                    done.insert(key);
                }
            }
        }
    }
    let mut states = serde_json::Map::new();
    for ((name, _), (_, peer)) in sessions.iter().zip(peers.iter()) {
        let state = history(&store, peer).await?;
        states.insert(
            name.clone(),
            json!({"inbox": state.inbox.len(), "outbox": state.outbox.len(), "batches": state.batches.len(),
                "acknowledged_batches": state.batches.iter().filter(|b| b.acknowledged_at.is_set()).count(),
                "debug": format!("{state:?}")}),
        );
    }
    std::fs::write(dir.join("backend_state.json"), serde_json::to_vec_pretty(&states)?)?;
    registration.stop().await?;
    Ok(())
}
