//! The record `/usage` reads for a sign-in whose provider reports no usage.
//!
//! Each such sign-in keeps its own ledger under `~/.trogonai-agent/usage-local/<key>/`, so
//! one sign-in's completions never count toward another's.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use trogonai_harness_host::{CancelToken, Clock, Entropy, LeafName, PrivateStore, Timer};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{GatewayTimestamp, GenerationId, GenerationRecord};
use trogonai_harness_usage::local::{Completion, Ledger, LedgerUnavailable, LocalKey, LocalRecord, LocalSignIn};

use crate::profile::store::Store;
use crate::report::ProfileEvent;

mod constants;
use constants::CROCKFORD;

/// A [`Ledger`] kept in the user's home directory.
///
/// Keeps each sign-in's store open between calls, so a completion adds only
/// what changed since the last one rather than reading the whole record again.
pub struct SignInLedger {
    home: PrivateStore,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: Arc<dyn Entropy>,
    stores: Mutex<HashMap<LocalKey, Store>>,
}

impl SignInLedger {
    /// A ledger under `home`, stamping completions with `clock` and naming
    /// them from `entropy`.
    #[must_use]
    pub fn new(home: PrivateStore, clock: Arc<dyn Clock>, timer: Arc<dyn Timer>, entropy: Arc<dyn Entropy>) -> Self {
        Self {
            home,
            clock,
            timer,
            entropy,
            stores: Mutex::new(HashMap::new()),
        }
    }

    fn take(&self, sign_in: &LocalSignIn) -> Option<Store> {
        self.stores
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(sign_in.key())
    }

    fn keep(&self, sign_in: &LocalSignIn, store: Store) {
        self.stores
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(sign_in.key().clone(), store);
    }

    async fn store(&self, sign_in: &LocalSignIn, dir: &PrivateStore) -> Result<Store, LedgerUnavailable> {
        match self.take(sign_in) {
            Some(store) => Ok(store),
            None => Store::open(dir).await.map_err(LedgerUnavailable::because),
        }
    }

    async fn created(&self, sign_in: &LocalSignIn) -> Option<PrivateStore> {
        let mut dir = self.home.clone();
        for name in path(sign_in) {
            dir = dir.child(&name).await.ok()?;
        }
        Some(dir)
    }

    async fn existing(&self, sign_in: &LocalSignIn) -> Result<Option<PrivateStore>, LedgerUnavailable> {
        let mut dir = self.home.clone();
        for name in path(sign_in) {
            match dir.existing_child(&name).await {
                Ok(Some(child)) => dir = child,
                Ok(None) => return Ok(None),
                Err(error) => return Err(LedgerUnavailable::because(error)),
            }
        }
        Ok(Some(dir))
    }

    fn mint(&self, now: UnixMillis) -> Option<GenerationId> {
        let mut random = [0u8; 10];
        self.entropy.fill(&mut random);
        let mut bits = u128::from(u64::try_from(now.as_millis()).ok()? & 0xFFFF_FFFF_FFFF) << 80;
        for (index, byte) in random.iter().enumerate() {
            bits |= u128::from(*byte) << (72 - 8 * index);
        }
        let mut raw = String::from("gen_");
        for index in 0..26 {
            let shift = 125 - 5 * index;
            raw.push(char::from(CROCKFORD[usize::try_from((bits >> shift) & 31).ok()?]));
        }
        GenerationId::parse(&raw).ok()
    }
}

fn path(sign_in: &LocalSignIn) -> [LeafName; 3] {
    [
        LeafName::new(".trogonai-agent").expect("a safe name"),
        LeafName::new("usage-local").expect("a safe name"),
        sign_in.key().leaf(),
    ]
}

#[async_trait(?Send)]
impl Ledger for SignInLedger {
    async fn record(
        &self,
        sign_in: &LocalSignIn,
        completion: &Completion,
        cancel: &CancelToken,
    ) -> Result<(), LedgerUnavailable> {
        let now = UnixMillis::from_system_time(self.clock.now())
            .ok_or_else(|| LedgerUnavailable::because("the clock reads before 1970"))?;
        let record = GenerationRecord {
            id: self
                .mint(now)
                .ok_or_else(|| LedgerUnavailable::because("no id could be made for the completion"))?,
            created_at: GatewayTimestamp::from_millis(now.as_millis()),
            model: completion.model().clone(),
            cost: completion.cost(),
            tokens: completion.tokens(),
            billable_web_search_calls: 0,
        };
        let dir = self
            .created(sign_in)
            .await
            .ok_or_else(|| LedgerUnavailable::because("the record's directory could not be prepared"))?;
        let mut store = self.store(sign_in, &dir).await?;
        let appended = store
            .append_event(
                &ProfileEvent::Generation(record),
                self.clock.as_ref(),
                self.timer.as_ref(),
                cancel,
            )
            .await;
        self.keep(sign_in, store);
        appended.map_err(LedgerUnavailable::because)?;
        Ok(())
    }

    async fn read(&self, sign_in: &LocalSignIn, cancel: &CancelToken) -> Result<LocalRecord, LedgerUnavailable> {
        let Some(dir) = self.existing(sign_in).await? else {
            return Ok(LocalRecord::default());
        };
        let mut store = self.store(sign_in, &dir).await?;
        let loaded = store.load(self.clock.as_ref(), self.timer.as_ref(), cancel).await;
        self.keep(sign_in, store);
        let loaded = loaded.map_err(LedgerUnavailable::because)?;
        Ok(LocalRecord {
            since: loaded.coverage_started_at,
            completions: loaded.facts,
        })
    }
}

#[cfg(test)]
mod tests;
