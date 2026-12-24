//! The shared usage cache: one file per sign-in under `~/.trogonai-agent/usage-cache/`.
//!
//! Every runtime process reads it without a lock, since writes land by rename,
//! and writes it under an exclusive lock as read, merge, write, rename, so a
//! newer answer is never replaced by an older one.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogonai_harness_host::{CancelToken, Clock, DurableError, LeafName, PrivateStore, Timer};
#[cfg(test)]
use trogonai_harness_types::profile::Profile;
use trogonai_harness_types::time::UnixMillis;

use crate::day::UtcDay;
use crate::report::{self, ModelRow, Scope};
use crate::{codex, grok};

mod constants;
pub use constants::{DIR_NAME, SCHEMA_VERSION};
use constants::{LOCK_WAIT, MAX_FILE_BYTES};

/// Whose numbers an entry holds: SHA-256, in hex, of the sign-in kind, a
/// stable subject and the team. The subject never reaches the file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Identity(String);

impl Identity {
    /// The identity of a sign-in.
    #[must_use]
    pub fn of(scope: Scope, subject: &str, team: &str) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"trogonai-usage-cache-v1\0");
        hash.update(scope.tag().as_bytes());
        hash.update(b"\0");
        hash.update(subject.as_bytes());
        hash.update(b"\0");
        hash.update(team.as_bytes());
        let digest = hash.finalize();
        Self(trogonai_harness_types::hex::encode(&digest))
    }

    /// The identity in hex.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[expect(
        clippy::expect_used,
        reason = "a hex digest with a fixed .json or .lock suffix is a single safe name"
    )]
    fn file(&self, suffix: &str) -> LeafName {
        LeafName::new(format!("{}{suffix}", self.0)).expect("a hex digest with a fixed suffix is a single safe name")
    }
}

/// Today's per-model numbers, from a fetch that started at `at_ms`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Today {
    /// The UTC day they cover.
    pub day: UtcDay,
    /// When the fetch started.
    pub at_ms: UnixMillis,
    /// Per-model numbers.
    pub models: Vec<ModelRow>,
}

/// The finished days before `day`: the 7d window's and this calendar month's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finished {
    /// The day they were read for.
    pub day: UtcDay,
    /// When the fetch started.
    pub at_ms: UnixMillis,
    /// The six finished days before `day`.
    pub days_7: Vec<ModelRow>,
    /// This month's finished days, empty on the 1st.
    pub month: Vec<ModelRow>,
}

/// A stamped value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stamped<T> {
    /// When the fetch that read it started.
    pub at_ms: UnixMillis,
    /// What it read.
    pub value: T,
}

/// Everything known about one sign-in.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Today's AI Gateway numbers.
    pub today: Option<Today>,
    /// The finished days' AI Gateway numbers.
    pub finished: Option<Finished>,
    /// A member's budget.
    pub budget: Option<Stamped<report::Budget>>,
    /// A ChatGPT plan's limits and activity.
    pub codex: Option<Stamped<codex::Usage>>,
    /// A Grok plan's allowance and credits.
    pub grok: Option<Stamped<grok::Usage>>,
}

impl Entry {
    /// Whether a reader would accept this entry.
    #[must_use]
    pub fn valid(&self) -> bool {
        self.today.as_ref().is_none_or(|t| valid_rows(&t.models))
            && self
                .finished
                .as_ref()
                .is_none_or(|f| valid_rows(&f.days_7) && valid_rows(&f.month))
            && self.budget.as_ref().is_none_or(|b| b.value.valid())
            && self.codex.as_ref().is_none_or(|c| c.value.valid())
            && self.grok.as_ref().is_none_or(|g| g.value.valid())
    }

    /// The day the stored finished days were read for.
    #[must_use]
    pub fn finished_day(&self) -> Option<UtcDay> {
        self.finished.as_ref().map(|f| f.day)
    }
}

fn valid_rows(rows: &[ModelRow]) -> bool {
    rows.len() <= report::MAX_MODELS && rows.iter().all(ModelRow::valid)
}

/// Combines what was stored with what a fetch returned, at wall time `now`.
///
/// Each part keeps the newer of the two: today, the budget and the plans by
/// fetch start, the finished days by day. A stored part stamped after `now`
/// was written while the clock ran ahead, so it yields to the fetch;
/// otherwise a backward clock correction would keep every later fetch out
/// until the clock caught up. Finished days count as ahead only when they are
/// for a later day, for the fetch too.
#[must_use]
pub fn merge(stored: &Entry, fetched: &Entry, now: UnixMillis) -> Entry {
    let today_now = UtcDay::of(now);
    let finished_by = |part: &Option<Finished>| part.clone().filter(|f| f.day <= today_now);
    let stored_codex = not_after(&stored.codex, now, |c| c.at_ms);
    let stored_grok = not_after(&stored.grok, now, |g| g.at_ms);
    Entry {
        today: newer(not_after(&stored.today, now, |t| t.at_ms), fetched.today.clone(), |t| {
            t.at_ms.as_millis()
        }),
        finished: newer(finished_by(&stored.finished), finished_by(&fetched.finished), |f| {
            f.day.days()
        }),
        budget: newer(
            not_after(&stored.budget, now, |b| b.at_ms),
            fetched.budget.clone(),
            |b| b.at_ms.as_millis(),
        ),
        codex: newer(stored_codex.clone(), fetched.codex.clone(), |c| c.at_ms.as_millis()).map(|mut result| {
            if let Some(stored) = &stored_codex {
                if result.value.profile.is_none() {
                    result.value.profile = stored.value.profile.clone();
                }
                if result.value.breakdown.is_none() {
                    result.value.breakdown = stored.value.breakdown.clone();
                }
            }
            result
        }),
        grok: newer(stored_grok.clone(), fetched.grok.clone(), |g| g.at_ms.as_millis()).map(|mut result| {
            if let Some(stored) = &stored_grok
                && result.value.settings.is_none()
            {
                result.value.settings = stored.value.settings.clone();
            }
            result
        }),
    }
}

fn not_after<T: Clone>(part: &Option<T>, now: UnixMillis, at: impl Fn(&T) -> UnixMillis) -> Option<T> {
    part.as_ref().filter(|p| at(p) <= now).cloned()
}

fn newer<T>(stored: Option<T>, fetched: Option<T>, key: impl Fn(&T) -> i64) -> Option<T> {
    match (stored, fetched) {
        (None, fetched) => fetched,
        (stored, None) => stored,
        (Some(s), Some(f)) => Some(if key(&f) >= key(&s) { f } else { s }),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    schema_version: u32,
    identity: String,
    #[serde(default)]
    today: Option<Today>,
    #[serde(default)]
    finished: Option<Finished>,
    #[serde(default)]
    budget: Option<Stamped<report::Budget>>,
    #[serde(default)]
    codex: Option<Stamped<codex::Usage>>,
    #[serde(default)]
    grok: Option<Stamped<grok::Usage>>,
}

/// The file contents for an entry.
#[must_use]
#[expect(
    clippy::expect_used,
    reason = "a cache entry is plain data with string map keys, which serde_json always serializes"
)]
pub fn encode(identity: &Identity, entry: &Entry) -> Vec<u8> {
    let wire = Wire {
        schema_version: SCHEMA_VERSION,
        identity: identity.0.clone(),
        today: entry.today.clone(),
        finished: entry.finished.clone(),
        budget: entry.budget.clone(),
        codex: entry.codex.clone(),
        grok: entry.grok.clone(),
    };
    serde_json::to_vec(&wire).expect("a cache entry always serializes")
}

/// Reads a cache file for `identity`. Anything malformed, from another
/// schema, or for another identity reads as absent.
#[must_use]
pub fn decode(identity: &Identity, bytes: &[u8]) -> Option<Entry> {
    let wire: Wire = serde_json::from_slice(bytes).ok()?;
    if wire.schema_version != SCHEMA_VERSION || wire.identity != identity.0 {
        return None;
    }
    let entry = Entry {
        today: wire.today,
        finished: wire.finished,
        budget: wire.budget,
        codex: wire.codex,
        grok: wire.grok,
    };
    entry.valid().then_some(entry)
}

/// The cache cannot take an entry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The entry is one a reader would reject, so it is not written.
    #[error("the usage entry is not one the cache can hold")]
    Invalid,
    /// The cache directory or file could not be written.
    #[error("the usage cache could not be written")]
    Unavailable,
}

/// `entry` as a reader would get it back from the file.
///
/// # Errors
///
/// [`StoreError::Invalid`] when the reader would reject it.
pub fn own(identity: &Identity, entry: &Entry) -> Result<Entry, StoreError> {
    if !entry.valid() {
        return Err(StoreError::Invalid);
    }
    decode(identity, &encode(identity, entry)).ok_or(StoreError::Invalid)
}

/// What a store waits on while it takes the lock.
#[derive(Clone, Copy)]
pub struct Waiting<'a> {
    /// The clock the wait is measured on.
    pub clock: &'a dyn Clock,
    /// What the wait sleeps on.
    pub timer: &'a dyn Timer,
    /// Stops the wait.
    pub cancel: &'a CancelToken,
}

#[expect(clippy::expect_used, reason = "DIR_NAME is a single safe name")]
fn dir_name() -> LeafName {
    LeafName::new(DIR_NAME).expect("the cache directory name is a single safe name")
}

/// Reads the stored entry for `identity` from the home directory, or `None`.
pub async fn read(home: &PrivateStore, identity: &Identity) -> Option<Entry> {
    let trogonai = home.existing_child(&home.profile_directory()).await.ok()??;
    let dir = trogonai.existing_child(&dir_name()).await.ok()??;
    read_in(&dir, identity).await
}

async fn read_in(dir: &PrivateStore, identity: &Identity) -> Option<Entry> {
    let file = dir.handle().open_child_file(&identity.file(".json")).await.ok()??;
    let bytes = file.read_all(MAX_FILE_BYTES).await.ok()?;
    decode(identity, &bytes)
}

/// Merges `fetched` into the stored entry under the identity's lock, at wall
/// time `now`, and writes the result by rename.
///
/// `held` is the caller's own copy of the entry: it counts as well, so a
/// process never stores less than it holds, even after the file was
/// unreadable and a store started over from less. Returns the merged entry.
///
/// # Errors
///
/// [`StoreError::Invalid`] when the merged entry is one a reader would
/// reject, which leaves the file as it was, and [`StoreError::Unavailable`]
/// when it could not be written.
pub async fn store(
    home: &PrivateStore,
    identity: &Identity,
    fetched: &Entry,
    now: UnixMillis,
    held: Option<&Entry>,
    waiting: Waiting<'_>,
) -> Result<Entry, StoreError> {
    let unavailable = |_: DurableError| StoreError::Unavailable;
    let trogonai = home.child(&home.profile_directory()).await.map_err(unavailable)?;
    let dir = trogonai.child(&dir_name()).await.map_err(unavailable)?;
    let _lock = dir
        .lock(
            &identity.file(".lock"),
            LOCK_WAIT,
            waiting.clock,
            waiting.timer,
            waiting.cancel,
        )
        .await
        .map_err(|_| StoreError::Unavailable)?;

    let stored = read_in(&dir, identity).await;
    let base = match (stored, held) {
        (Some(stored), Some(held)) => merge(held, &stored, now),
        (Some(stored), None) => stored,
        (None, held) => held.cloned().unwrap_or_default(),
    };
    let merged = merge(&base, fetched, now);
    if !merged.valid() {
        return Err(StoreError::Invalid);
    }
    let bytes = encode(identity, &merged);
    match dir.replace(&identity.file(".json"), &bytes).await {
        Ok(()) | Err(DurableError::Indeterminate(_)) => {}
        Err(_) => return Err(StoreError::Unavailable),
    }
    decode(identity, &bytes).ok_or(StoreError::Invalid)
}

#[cfg(test)]
mod tests;
