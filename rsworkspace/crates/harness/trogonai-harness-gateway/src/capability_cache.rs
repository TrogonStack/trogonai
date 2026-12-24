//! What a model can do, answered once from the catalog and then remembered.
//!
//! Three states, and the difference between two of them is the whole point. A
//! catalog fetch that was cancelled leaves the cache untouched, because the
//! caller changing their mind says nothing about whether the catalog is
//! reachable; the next ask tries again. A fetch that genuinely failed is
//! remembered as failed, so a session with no route to the gateway does not
//! spend every turn asking again and waiting for the same timeout.
//!
//! In both failing cases the answer is the route's own fallback for the model.
//! That is a worse answer, never a missing one: a turn that cannot reach the
//! catalog still has to be sent somewhere. Which guesses that fallback is
//! willing to make belongs to the route rather than here, because this cache
//! serves every route and a family window is only true on the one that
//! publishes it.

use std::time::Duration;

use trogonai_harness_auth::CatalogAccess;
use trogonai_harness_host::{Clock, Tracer, trace_log};
use trogonai_harness_types::{ModelId, ProviderId};

use crate::capabilities::{CancelledError, Capabilities, CapabilityResolver, ImageInputSupport};
use crate::catalog_journal::{CatalogTrail, LookupOutcome};
use crate::model_catalog::{
    AccessMetadata, CatalogEntry, CatalogLoader, CatalogOutcome, CatalogRequest, FailureCategory,
};

mod constants;
use constants::TRACE_SCOPE;

/// What a route assumes about a model before, or without, its catalog.
pub type FallbackCapabilities = fn(&str) -> Capabilities;

/// What the cache has to answer from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum State {
    /// Nothing has been asked yet.
    #[default]
    Idle,
    /// The catalog the gateway answered with.
    Ready(Vec<CatalogEntry>),
    /// The catalog could not be fetched, and asking again is not worth it.
    Failed,
}

/// What a catalog in hand was asked for as.
///
/// One value means neither comparison can be forgotten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Asked {
    /// Which route answered.
    provider: ProviderId,
    /// What was sent to it.
    access: AccessMetadata,
}

/// A fetch that has already happened, and when.
#[derive(Debug, Clone, Copy)]
struct Attempt {
    /// How long the host had been up when the fetch was made.
    at: Duration,
    /// What that fetch asked for.
    asked: Asked,
}

/// One session's answer to what each model can do.
#[derive(Debug)]
pub struct CatalogCapabilities {
    state: State,
    attempt: Option<Attempt>,
    fallback: FallbackCapabilities,
    tracer: Tracer,
    trail: Option<CatalogTrail>,
}

impl Default for CatalogCapabilities {
    fn default() -> Self {
        Self {
            state: State::default(),
            attempt: None,
            fallback: Capabilities::for_model,
            tracer: Tracer::default(),
            trail: None,
        }
    }
}

impl CatalogCapabilities {
    /// A cache that has not asked for anything yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reports which of the five ways each lookup was answered.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Writes each load, lookup miss, and image admission to the `/trace` trail.
    #[must_use]
    pub fn with_trail(mut self, trail: CatalogTrail) -> Self {
        self.trail = Some(trail);
        self
    }

    /// Answers from `fallback` whenever the catalog cannot answer.
    ///
    /// Without one the cache assumes nothing beyond the model's identity, which
    /// is the right answer for a route that publishes no families of its own.
    #[must_use]
    pub fn with_fallback(mut self, fallback: FallbackCapabilities) -> Self {
        self.fallback = fallback;
        self
    }

    /// Whether the last catalog fetch failed and the cache is not retrying yet.
    #[must_use]
    pub fn is_catalog_unavailable(&self) -> bool {
        matches!(self.state, State::Failed)
    }

    /// What this route assumes about `model` with no catalog to go on.
    #[must_use]
    pub fn fallback(&self, model: &ModelId) -> Capabilities {
        (self.fallback)(model.as_str())
    }

    /// Fetches the catalog, unless what is already held still answers.
    ///
    /// Held answers go stale three ways: the route changed, what was sent to it
    /// changed, or the source says its list moves and enough time has passed. A
    /// catalog fetched for a different access is dropped rather than kept
    /// alongside, because a shorter list left in place would go on answering as
    /// though it were the whole one.
    ///
    /// # Errors
    ///
    /// [`CancelledError`] when the caller stopped waiting. Nothing is recorded in
    /// that case, so the next ask fetches rather than inheriting a verdict the
    /// gateway never gave.
    pub async fn refresh_if_due(
        &mut self,
        loader: &CatalogLoader<'_>,
        request: &CatalogRequest<'_>,
        clock: &dyn Clock,
    ) -> Result<(), CancelledError> {
        let now = clock.elapsed();
        let asked = Asked {
            provider: loader.provider_id(),
            access: AccessMetadata::of(request.access),
        };
        let differently_asked = self.attempt.is_none_or(|attempt| attempt.asked != asked);
        let expired = self.attempt.is_some_and(|attempt| {
            loader
                .refresh_interval()
                .is_some_and(|interval| now.saturating_sub(attempt.at) >= interval)
        });
        if !matches!(self.state, State::Idle) && !differently_asked && !expired {
            return Ok(());
        }

        match loader.load(request).await {
            CatalogOutcome::Loaded { catalog, provenance } => {
                if let Some(trail) = &self.trail {
                    trail.load_ready(catalog.len(), &provenance);
                }
                self.state = State::Ready(catalog);
                self.attempt = Some(Attempt { at: now, asked });
                Ok(())
            }
            CatalogOutcome::Failed(failed) => {
                if failed.failure.category == FailureCategory::Cancellation {
                    return Err(CancelledError);
                }
                self.attempt = Some(Attempt { at: now, asked });
                let retained = !differently_asked && self.entries().is_some_and(|it| !it.is_empty());
                if let Some(entries) = self.entries().filter(|_| differently_asked) {
                    trace_log!(
                        self.tracer,
                        TRACE_SCOPE,
                        "dropping model catalog after access changed entries={}",
                        entries.len()
                    );
                }
                if !retained {
                    self.state = State::Failed;
                }
                if let Some(trail) = &self.trail {
                    trail.load_failed(&failed, retained);
                }
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "model catalog refresh failed category={} retained={retained}",
                    failed.failure.category
                );
                Ok(())
            }
        }
    }

    /// Hands the cache a catalog somebody else already fetched.
    ///
    /// Whoever loaded it says what it was loaded as, so the next
    /// [`refresh_if_due`](Self::refresh_if_due) can tell whether it still answers the question
    /// being asked.
    pub fn adopt(
        &mut self,
        catalog: Vec<CatalogEntry>,
        provider: ProviderId,
        access: CatalogAccess<'_>,
        clock: &dyn Clock,
    ) {
        if let Some(trail) = &self.trail {
            trail.load_adopted(catalog.len());
        }
        self.state = State::Ready(catalog);
        self.attempt = Some(Attempt {
            at: clock.elapsed(),
            asked: Asked {
                provider,
                access: AccessMetadata::of(access),
            },
        });
    }

    /// What `model` can do, fetching the catalog if this is the first ask.
    ///
    /// # Errors
    ///
    /// [`CancelledError`] when the caller stopped waiting. The cache stays empty in
    /// that case, so the next ask fetches rather than inheriting a verdict the
    /// gateway never gave.
    pub async fn lookup(
        &mut self,
        loader: &CatalogLoader<'_>,
        request: &CatalogRequest<'_>,
        clock: &dyn Clock,
        model: &ModelId,
    ) -> Result<Capabilities, CancelledError> {
        if matches!(self.state, State::Idle)
            && let Err(cancelled) = self.refresh_if_due(loader, request, clock).await
        {
            self.note_lookup(model, LookupOutcome::Cancelled);
            return Err(cancelled);
        }

        let (capabilities, lookup) = self.answer(model);
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "model catalog lookup outcome={} model={model}",
            lookup.name()
        );
        self.note_lookup(model, lookup);
        Ok(capabilities)
    }

    /// What `model` can do from what is held, and how the held catalog answered.
    fn answer(&self, model: &ModelId) -> (Capabilities, LookupOutcome) {
        match &self.state {
            State::Ready(catalog) => match entry_for(catalog, model) {
                Some(entry) => (
                    self.fallback(model).merge(Some(&entry.gateway_metadata())),
                    LookupOutcome::ReadyHit,
                ),
                None => (self.fallback(model), LookupOutcome::MissingEntry),
            },
            State::Failed => (self.fallback(model), LookupOutcome::CacheFailed),
            State::Idle => (self.fallback(model), LookupOutcome::CacheUnavailable),
        }
    }

    fn note_lookup(&self, model: &ModelId, outcome: LookupOutcome) {
        if let Some(trail) = &self.trail {
            trail.lookup(model, outcome);
        }
    }

    /// The catalog itself, once there is one.
    #[must_use]
    pub fn entries(&self) -> Option<&[CatalogEntry]> {
        match &self.state {
            State::Ready(catalog) => Some(catalog),
            State::Idle | State::Failed => None,
        }
    }
}

impl CapabilityResolver for CatalogCapabilities {
    fn catalog_unavailable(&self) -> bool {
        self.is_catalog_unavailable()
    }
    fn available(&self, model: &ModelId) -> Capabilities {
        match &self.state {
            State::Ready(catalog) => match entry_for(catalog, model) {
                Some(entry) => self.fallback(model).merge(Some(&entry.gateway_metadata())),
                None => self.fallback(model),
            },
            State::Idle | State::Failed => self.fallback(model),
        }
    }

    /// Answers from what is already cached, which is why it cannot be cancelled.
    ///
    /// A caller holding one of these as a [`CapabilityResolver`] is past the
    /// point where fetching is allowed to block a turn.
    fn resolve(&self, model: &ModelId) -> Result<Capabilities, CancelledError> {
        let (capabilities, lookup) = self.answer(model);
        self.note_lookup(model, lookup);
        Ok(capabilities)
    }

    fn note_image_admission(&self, model: &ModelId, support: ImageInputSupport) {
        if let Some(trail) = &self.trail {
            trail.image_admission(model, support);
        }
    }

    fn catalog_ids(&self) -> Option<Vec<ModelId>> {
        self.entries()
            .map(|entries| entries.iter().map(|entry| entry.id.clone()).collect())
    }
}

/// The catalog's entry for `model`, when it has one.
fn entry_for<'a>(catalog: &'a [CatalogEntry], model: &ModelId) -> Option<&'a CatalogEntry> {
    catalog.iter().find(|entry| &entry.id == model)
}

#[cfg(test)]
mod tests;
