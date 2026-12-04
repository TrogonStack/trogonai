//! Where model-catalog outcomes are written down for the `/trace` report.

use std::fmt;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use trogonai_harness_host::Clock;
use trogonai_harness_types::{HttpStatus, ModelId};

use crate::capabilities::ImageInputSupport;
use crate::model_catalog::{FailedOutcome, Provenance};

/// What catalog operation produced a breadcrumb.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CatalogEventKind {
    /// A catalog load settled.
    Load,
    /// A model capability lookup settled.
    Lookup,
    /// Image admission checked model capabilities.
    ImageGate,
}

impl CatalogEventKind {
    /// Stable name used by `/trace`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Lookup => "lookup",
            Self::ImageGate => "image_gate",
        }
    }
}

/// How a catalog answered one capability lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupOutcome {
    /// The catalog describes the model.
    ReadyHit,
    /// The catalog loaded and does not list the model.
    MissingEntry,
    /// The catalog could not be fetched.
    CacheFailed,
    /// No catalog fetch has settled.
    CacheUnavailable,
    /// The caller stopped waiting for the fetch.
    Cancelled,
}

impl LookupOutcome {
    /// Stable name used in trace details.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ReadyHit => "ready_hit",
            Self::MissingEntry => "missing_entry",
            Self::CacheFailed => "cache_failed",
            Self::CacheUnavailable => "cache_unavailable",
            Self::Cancelled => "cancelled",
        }
    }

    /// A model the catalog does not list is evidence, not a failure: route
    /// fallbacks resolve such models on every turn, so flagging it would leave
    /// a permanent false alarm in Problems.
    #[must_use]
    pub const fn is_failure(self) -> bool {
        matches!(self, Self::CacheFailed | Self::CacheUnavailable)
    }
}

/// One catalog breadcrumb about to be recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogEvent<'a> {
    /// Which operation settled.
    pub kind: CatalogEventKind,
    /// Whether the operation failed. Informational outcomes are not failures.
    pub failed: bool,
    /// When it settled, in milliseconds since the Unix epoch.
    pub timestamp_ms: i64,
    /// Model slugs, outcomes, and counters only; never credentials or prompts.
    pub detail: &'a str,
}

/// Where catalog breadcrumbs are written for `/trace`.
pub trait ModelCatalogJournal: Send + Sync {
    /// Records one catalog breadcrumb.
    fn record_model_catalog(&self, event: CatalogEvent<'_>);
}

/// A journal paired with the clock that stamps what is written to it.
#[derive(Clone)]
pub struct CatalogTrail {
    journal: Arc<dyn ModelCatalogJournal>,
    clock: Arc<dyn Clock>,
}

impl CatalogTrail {
    /// Stamps events with `clock` and writes them to `journal`.
    #[must_use]
    pub fn new(journal: Arc<dyn ModelCatalogJournal>, clock: Arc<dyn Clock>) -> Self {
        Self { journal, clock }
    }

    /// Records a settled catalog fetch.
    pub fn load_ready(&self, entries: usize, provenance: &Provenance) {
        self.record(
            CatalogEventKind::Load,
            false,
            format_args!(
                "outcome=ready entries={entries} reused_previous=false anonymous_fallback={} fallback_failure={}",
                provenance.anonymous_fallback_used,
                provenance.fallback_failure.is_some()
            ),
        );
    }

    /// Records a catalog fetch that failed.
    pub fn load_failed(&self, failed: &FailedOutcome, kept_previous_catalog: bool) {
        self.record(
            CatalogEventKind::Load,
            true,
            format_args!(
                "outcome=failed category={} status={} retryable={} anonymous_fallback={} kept_previous_catalog={kept_previous_catalog}",
                failed.failure.category,
                failed.failure.http_status.map_or(0, HttpStatus::code),
                failed.failure.retryable,
                failed.anonymous_fallback_used
            ),
        );
    }

    /// Records a catalog installed from one fetched elsewhere.
    pub fn load_adopted(&self, entries: usize) {
        self.record(
            CatalogEventKind::Load,
            false,
            format_args!("outcome=adopted entries={entries}"),
        );
    }

    /// Records a capability lookup, except a hit, which is the unremarkable case.
    pub fn lookup(&self, model: &ModelId, outcome: LookupOutcome) {
        if outcome != LookupOutcome::ReadyHit {
            self.record(
                CatalogEventKind::Lookup,
                outcome.is_failure(),
                format_args!("outcome={} model={model}", outcome.name()),
            );
        }
    }

    /// Records the image support a turn carrying images resolved.
    ///
    /// Unconfirmed support is a failure. Non-native support is informational,
    /// because the Vision tool can still stand in for the model.
    pub fn image_admission(&self, model: &ModelId, support: ImageInputSupport) {
        let (name, failed) = match support {
            ImageInputSupport::Native => return,
            ImageInputSupport::NonNative => ("non_native", false),
            ImageInputSupport::Unknown => ("unknown", true),
        };
        self.record(
            CatalogEventKind::ImageGate,
            failed,
            format_args!("model={model} image_support={name}"),
        );
    }

    fn record(&self, kind: CatalogEventKind, failed: bool, detail: fmt::Arguments<'_>) {
        let timestamp_ms = self
            .clock
            .now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
            .unwrap_or(0);
        self.journal.record_model_catalog(CatalogEvent {
            kind,
            failed,
            timestamp_ms,
            detail: &detail.to_string(),
        });
    }
}

impl fmt::Debug for CatalogTrail {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("CatalogTrail").finish_non_exhaustive()
    }
}
