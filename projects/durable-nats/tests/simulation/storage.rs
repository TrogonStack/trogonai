//! The same blob loader and CAS writer as the server, over a revisioned KV.
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use durable_nats::pipeline::PipelineIo;
use durable_nats::protocol::{OutgoingMessage, OutgoingTimeout};
use durable_nats::state_blob::{load_origin, save_origin, BlobEntry, BlobKv};
use durable_nats::store::{kv_key, Cache, CacheEntry, OriginState, PayloadLimit, StoreError};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};

use super::engine::Published;

pub type Counts = BTreeMap<&'static str, usize>;

#[derive(Default)]
pub struct Storage {
    history: Mutex<HashMap<String, Vec<BlobEntry>>>,
    pub published: Mutex<Vec<Published>>,
    pub trace: Mutex<Vec<String>>,
    pub counts: Mutex<Counts>,
    pub diagnostics: bool,
    decisions: Mutex<Vec<String>>,
}

impl Storage {
    pub fn new(diagnostics: bool) -> Self {
        Self {
            diagnostics,
            ..Self::default()
        }
    }

    pub fn decisions(&self) -> Vec<String> {
        self.decisions.lock().unwrap().clone()
    }

    // Keep only fingerprints. Production creates fresh IDs on every replay.
    pub fn observe(&self, label: &str, value: impl serde::Serialize) {
        fn normalize(value: &mut Value) {
            match value {
                Value::Object(fields) => {
                    fields.remove("corrId");
                    fields.remove("token");
                    if fields.contains_key("until") {
                        fields.remove("owner");
                    }
                    fields.values_mut().for_each(normalize);
                }
                Value::Array(items) => items.iter_mut().for_each(normalize),
                _ => {}
            }
        }
        let mut value = serde_json::to_value(value).unwrap();
        normalize(&mut value);
        // Sorted explicitly: test builds get serde_json's preserve_order through trogon-nats.
        value.sort_all_objects();
        let digest = Sha256::digest(serde_json::to_vec(&value).unwrap());
        self.decisions
            .lock()
            .unwrap()
            .push(format!("{label} {digest:x}"));
    }

    pub fn hit(&self, interaction: &'static str) {
        *self.counts.lock().unwrap().entry(interaction).or_default() += 1;
    }

    pub fn log(&self, event: String) {
        if self.diagnostics {
            self.trace.lock().unwrap().push(event);
        }
    }

    pub fn drain(&self) -> Vec<Published> {
        std::mem::take(&mut *self.published.lock().unwrap())
    }

    pub fn head(&self, key: &str) -> u64 {
        self.history
            .lock()
            .unwrap()
            .get(key)
            .map_or(0, |v| v.len() as u64)
    }

    pub fn state(&self, origin: &str) -> OriginState {
        let data = self.history.lock().unwrap();
        match data.get(&kv_key(origin)).and_then(|v| v.last()) {
            Some(entry) => {
                let mut state: OriginState = serde_json::from_slice(&entry.value).unwrap();
                state.retry_ttl = durable_nats::protocol::TASK_RETRY_TTL;
                state
            }
            None => OriginState::new(origin),
        }
    }

    pub fn append(&self, key: &str, value: Vec<u8>, expected: u64) -> Result<u64, StoreError> {
        let mut data = self.history.lock().unwrap();
        let versions = data.entry(key.to_owned()).or_default();
        if versions.len() as u64 != expected {
            return Err(StoreError::CasConflict);
        }
        let revision = expected + 1;
        versions.push(BlobEntry {
            value,
            revision,
            deleted: false,
        });
        Ok(revision)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Fault {
    #[default]
    Healthy,
    BeforeCommit,
    AfterCommit,
    HoldOutbox,
    PartialMessages,
    PartialTimers,
    CrashAfterPublish,
    Clear,
    Unavailable(usize),
    Direct(u64),
}

pub struct Paused {
    pub proposed: OriginState,
    pub context: String,
    pub resume: oneshot::Sender<()>,
}

pub struct Io<'a> {
    pub db: &'a Storage,
    pub context: String,
    pub fault: Fault,
    pub pause: Option<mpsc::UnboundedSender<Paused>>,
    pub limit: PayloadLimit,
    pub read_number: AtomicUsize,
    saves: AtomicUsize,
}

impl<'a> Io<'a> {
    pub fn new(db: &'a Storage, context: String, fault: Fault) -> Self {
        Self {
            db,
            context,
            fault,
            pause: None,
            limit: PayloadLimit::unbounded(),
            read_number: AtomicUsize::new(0),
            saves: AtomicUsize::new(0),
        }
    }

    pub fn log(&self, event: impl std::fmt::Display) {
        self.db.log(format!("{} {event}", self.context));
    }

    fn read(&self, key: &str, direct: Option<u64>) -> Option<BlobEntry> {
        let data = self.db.history.lock().unwrap();
        let versions = data.get(key).map_or(&[][..], Vec::as_slice);
        let latest = versions.len() as u64;
        let observed = direct.unwrap_or(latest);
        let entry = observed
            .checked_sub(1)
            .and_then(|n| versions.get(n as usize))
            .cloned();
        let source = if direct.is_some() {
            self.db.hit(match &entry {
                None => "direct_missing",
                Some(v) if v.revision < latest => "direct_stale",
                _ => "direct_fresh",
            });
            "direct"
        } else {
            "authority"
        };
        let kind = if key.starts_with("blob.chunk.") {
            "chunk"
        } else {
            "head"
        };
        self.log(format!(
            "read {kind} source={source} observed={} latest={latest}",
            entry.as_ref().map_or(0, |v| v.revision)
        ));
        entry
    }

    fn publish(
        &self,
        items: impl Iterator<Item = Published>,
        kind: &str,
        partial: bool,
    ) -> anyhow::Result<()> {
        for (index, item) in items.enumerate() {
            if partial && index == 1 {
                self.db.hit(if kind == "message" {
                    "partial_messages"
                } else {
                    "partial_timers"
                });
                self.log(format!("publish {kind} failed at index={index}"));
                anyhow::bail!("interrupted batch");
            }
            self.db.published.lock().unwrap().push(item);
            self.log(format!("published {kind} index={index}"));
        }
        Ok(())
    }
}

impl BlobKv for Io<'_> {
    async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        let revision = match self.fault {
            Fault::Direct(rev) => rev,
            _ => self.db.head(key),
        };
        Ok(self.read(key, Some(revision)))
    }

    async fn authoritative_entry_bounded(
        &self,
        key: &str,
        limit: PayloadLimit,
    ) -> Result<Option<BlobEntry>, StoreError> {
        assert_eq!(limit, self.limit);
        let number = self.read_number.fetch_add(1, Ordering::SeqCst);
        if self.fault == Fault::Unavailable(number) {
            self.db.hit("authority_unavailable");
            self.log(format!(
                "read source=authority observed=unavailable latest={} index={number}",
                self.db.head(key)
            ));
            return Err(StoreError::Kv("authority unavailable".into()));
        }
        if matches!(self.fault, Fault::Direct(_)) {
            return self.entry(key).await;
        }
        Ok(self.read(key, None))
    }

    async fn create(&self, key: &str, value: Vec<u8>) -> Result<u64, StoreError> {
        self.db.append(key, value, 0)
    }

    async fn update(&self, key: &str, value: Vec<u8>, revision: u64) -> Result<u64, StoreError> {
        self.db.append(key, value, revision)
    }

    async fn purge(&self, _: &str, _: u64) -> Result<(), StoreError> {
        unreachable!("no garbage collection during a schedule")
    }
}

impl PipelineIo for Io<'_> {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        let cached = cache.contains_key(origin);
        if !cached {
            let (state, revision) = load_origin(self, origin, self.limit)
                .await?
                .unwrap_or_else(|| (OriginState::new(origin), 0));
            cache.insert(origin.into(), CacheEntry { state, revision });
        }
        let entry = &cache[origin];
        let source = if cached {
            "cache"
        } else if matches!(self.fault, Fault::Direct(_)) {
            "direct"
        } else {
            "authority"
        };
        let latest = self.db.head(&kv_key(origin));
        let pending = entry
            .state
            .promises
            .values()
            .filter(|p| p.is_pending())
            .count();
        let seq = entry.state.last_settlement_seq;
        self.log(format!("dispatch source={source} observed={} latest={latest} pending={pending} settlement_seq={seq}", entry.revision));
        self.db.observe("load", (entry.revision, &entry.state));
        Ok(())
    }

    async fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &OriginState,
        revision: u64,
    ) -> Result<u64, StoreError> {
        let index = self.saves.fetch_add(1, Ordering::SeqCst);
        self.log(format!("save attempted={revision}"));
        self.db.observe("save", (revision, state));
        if let Some(tx) = &self.pause {
            let (resume, wait) = oneshot::channel();
            tx.send(Paused {
                proposed: state.clone(),
                context: self.context.clone(),
                resume,
            })
            .unwrap();
            wait.await.unwrap();
        }
        if self.fault == Fault::BeforeCommit || (self.fault == Fault::Clear && index == 1) {
            if self.fault == Fault::Clear {
                assert!(state.messages.is_empty() && state.timeouts.is_empty());
                self.db.hit("clear_failed");
            } else {
                self.db.hit("before_commit");
            }
            self.log("save failed committed=false");
            return Err(StoreError::Kv("save failed".into()));
        }
        let result = save_origin(self, origin, state, revision, self.limit).await;
        if matches!(result, Err(StoreError::CasConflict)) {
            let latest = self.db.head(&kv_key(origin));
            self.log(format!(
                "conflict attempted={revision} latest={latest} committed=false"
            ));
            if latest > revision {
                self.db.hit("stale_cas");
            }
        }
        let next = result?;
        self.log(format!("committed revision={next}"));
        if self.fault == Fault::AfterCommit {
            self.db.hit("after_commit");
            self.log("save failed committed=true");
            return Err(StoreError::Kv("save acknowledgement lost".into()));
        }
        cache.insert(
            origin.into(),
            CacheEntry {
                state: state.clone(),
                revision: next,
            },
        );
        Ok(next)
    }

    async fn publish_messages(&self, items: &[OutgoingMessage]) -> anyhow::Result<()> {
        self.db.observe("messages", items);
        self.publish(
            items.iter().cloned().map(Published::Message),
            "message",
            self.fault == Fault::PartialMessages,
        )
    }

    async fn publish_timeouts(&self, items: &[OutgoingTimeout]) -> anyhow::Result<()> {
        self.db.observe("timers", items);
        self.publish(
            items.iter().cloned().map(Published::Timeout),
            "timer",
            self.fault == Fault::PartialTimers,
        )?;
        if self.fault == Fault::CrashAfterPublish {
            self.db.hit("crash_after_publish");
            self.log("process lost before clear");
            std::future::pending().await
        } else {
            Ok(())
        }
    }
}
