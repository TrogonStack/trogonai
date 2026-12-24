//! Usage the runtime records itself, for a sign-in whose provider reports none.
//!
//! The record is kept by a [`Ledger`] the host supplies; this module decides
//! which sign-ins fall back to it and turns what it holds into the same
//! periods `/usage` shows for a provider's own reports.

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use trogonai_harness_host::{CancelToken, LeafName};
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{GenerationRecord, GenerationTokens, ModelId, ProviderId};

use crate::cache::{Entry, Finished, Today};
use crate::day::UtcDay;
use crate::report::{ModelRow, Totals};

/// A sign-in whose provider has no usage endpoint, so the runtime counts its
/// completions itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSignIn {
    key: LocalKey,
    label: String,
}

impl LocalSignIn {
    /// The local sign-in for `source` on `provider`, or `None` when the
    /// provider reports usage of its own.
    #[must_use]
    pub fn of(source: CredentialSource, provider: ProviderId) -> Option<Self> {
        let via = match source {
            CredentialSource::VercelOidcToken => "Vercel OIDC token",
            CredentialSource::HostManaged => "host-managed sign-in",
            CredentialSource::Configured => "configured provider",
            CredentialSource::TrogonaiLogin
            | CredentialSource::StoredKey
            | CredentialSource::AiGatewayApiKey
            | CredentialSource::ChatgptSubscription
            | CredentialSource::GrokSubscription => return None,
        };
        Some(Self {
            key: LocalKey::of(source, provider),
            label: format!("{} via {via} (recorded locally by trogonai)", provider.label()),
        })
    }

    /// Which record this sign-in's completions go to.
    #[must_use]
    pub const fn key(&self) -> &LocalKey {
        &self.key
    }

    /// Who the numbers belong to, shown in the heading.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }
}

/// SHA-256, in hex, of a local sign-in's source and provider.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalKey(String);

impl LocalKey {
    fn of(source: CredentialSource, provider: ProviderId) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"trogonai-usage-local-v1\0");
        hash.update(source.label().as_bytes());
        hash.update(b"\0");
        hash.update(provider.label().as_bytes());
        let digest = hash.finalize();
        Self(trogonai_harness_types::hex::encode(&digest))
    }

    /// The key in hex.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The key as a directory name.
    #[must_use]
    #[expect(clippy::expect_used, reason = "a hex digest is a single safe name")]
    pub fn leaf(&self) -> LeafName {
        LeafName::new(self.0.clone()).expect("a hex digest is a single safe name")
    }
}

/// What one completion spent, as the turn that made it reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    model: ModelId,
    tokens: GenerationTokens,
    charged_micros: Option<u64>,
}

impl Completion {
    /// A completion from the counts a provider reported; `output` includes
    /// `reasoning`. `None` when it reported neither input nor output, or a
    /// count that does not fit.
    #[must_use]
    pub fn new(model: ModelId, input: Option<u64>, output: Option<u64>, reasoning: Option<u64>) -> Option<Self> {
        if input.is_none() && output.is_none() {
            return None;
        }
        let output = output.unwrap_or(0);
        let reasoning = reasoning.map(|reasoning| reasoning.min(output));
        let completion = output - reasoning.unwrap_or(0);
        let tokens = GenerationTokens::new(input.unwrap_or(0), completion, 0, 0, reasoning)?;
        Some(Self {
            model,
            tokens,
            charged_micros: None,
        })
    }

    /// The same completion, with what its provider said it charged, in
    /// millionths of a US dollar.
    #[must_use]
    pub const fn charged(mut self, micros: Option<u64>) -> Self {
        self.charged_micros = micros;
        self
    }

    /// What its provider said it charged, when it said. A completion whose
    /// provider reports no charge is recorded as free: nothing was billed
    /// that trogonai knows of.
    #[must_use]
    pub fn cost(&self) -> trogonai_harness_types::GenerationCost {
        self.charged_micros
            .and_then(|micros| {
                #[allow(clippy::cast_precision_loss)]
                let dollars = micros as f64 / 1_000_000.0;
                trogonai_harness_types::GenerationCost::new(dollars)
            })
            .unwrap_or(trogonai_harness_types::GenerationCost::FREE)
    }

    /// The model that served it.
    #[must_use]
    pub const fn model(&self) -> &ModelId {
        &self.model
    }

    /// What it spent.
    #[must_use]
    pub const fn tokens(&self) -> GenerationTokens {
        self.tokens
    }
}

/// The runtime's local record could not be read or added to, and why.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("trogonai's local usage record is unavailable: {reason}")]
pub struct LedgerUnavailableError {
    reason: String,
}

impl LedgerUnavailableError {
    /// The record failed for `reason`.
    #[must_use]
    pub fn because(reason: impl std::fmt::Display) -> Self {
        Self {
            reason: reason.to_string(),
        }
    }

    /// What went wrong.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// The former name of [`LedgerUnavailableError`].
pub type LedgerUnavailable = LedgerUnavailableError;

/// What a sign-in's record holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalRecord {
    /// When the record starts, when it holds anything: completions before
    /// it are not counted.
    pub since: Option<UnixMillis>,
    /// Every completion it still holds.
    pub completions: Vec<GenerationRecord>,
}

/// Where a local sign-in's completions are kept.
#[async_trait(?Send)]
pub trait Ledger: Send + Sync {
    /// Adds one completion to the sign-in's record.
    async fn record(
        &self,
        sign_in: &LocalSignIn,
        completion: &Completion,
        cancel: &CancelToken,
    ) -> Result<(), LedgerUnavailableError>;

    /// What the sign-in's record holds.
    async fn read(&self, sign_in: &LocalSignIn, cancel: &CancelToken) -> Result<LocalRecord, LedgerUnavailableError>;
}

/// The cache entry `/usage` shows for `records` at `now`: today's numbers,
/// and the finished days of the week and month, the same ranges a provider
/// report covers.
#[must_use]
pub fn entry(records: &[GenerationRecord], now: UnixMillis) -> Entry {
    let day = UtcDay::of(now);
    let mut today = Vec::new();
    let mut days_7 = Vec::new();
    let mut month = Vec::new();
    for record in records {
        let at = UtcDay::of(UnixMillis::new(record.created_at.as_millis()));
        if at == day {
            add(&mut today, record);
        }
        if at < day && at >= day.plus(-6) {
            add(&mut days_7, record);
        }
        if at < day && at >= day.month_start() {
            add(&mut month, record);
        }
    }
    Entry {
        today: Some(Today {
            day,
            at_ms: now,
            models: today,
        }),
        finished: Some(Finished {
            day,
            at_ms: now,
            days_7,
            month,
        }),
        ..Entry::default()
    }
}

fn add(rows: &mut Vec<ModelRow>, record: &GenerationRecord) {
    let tokens = record.tokens;
    let totals = Totals {
        request_count: 1,
        input_tokens: tokens.prompt(),
        output_tokens: tokens.output(),
        cache_read_tokens: tokens.cache_read(),
        cache_write_tokens: tokens.cache_write(),
        reasoning_tokens: tokens.reasoning().unwrap_or(0),
        total_cost: record.cost.amount(),
        ..Totals::default()
    };
    let model = record.model.as_str();
    match rows.iter_mut().find(|row| row.model == model) {
        Some(row) => row.totals.add(&totals),
        None => rows.push(ModelRow {
            model: model.to_owned(),
            totals,
        }),
    }
}

#[cfg(test)]
mod tests;
