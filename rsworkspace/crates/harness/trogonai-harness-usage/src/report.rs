//! AI Gateway usage reports: the request paths and what comes back.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ParseError;
use crate::day::UtcDay;
use crate::json::{self, Num, Object};

mod constants;
pub(crate) use constants::MAX_MODEL_NAME_BYTES;
pub use constants::{MAX_BODY_BYTES, MAX_MODELS};

/// Whose usage is read, chosen by how the runtime is signed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// trogonai-agent login: the signed-in member of a team.
    Member,
    /// An AI Gateway API key: that key only.
    ApiKey,
    /// A ChatGPT plan through Codex.
    Codex,
    /// A Grok plan.
    Grok,
    /// A provider that reports no usage: what the runtime recorded of its completions.
    Local,
}

impl Scope {
    /// Whether usage comes from AI Gateway reports rather than a plan.
    #[must_use]
    pub const fn reads_reports(self) -> bool {
        matches!(self, Self::Member | Self::ApiKey)
    }

    /// The name this scope is keyed under.
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Member => "member",
            Self::ApiKey => "api_key",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::Local => "local",
        }
    }
}

/// Usage summed over requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    /// Requests made.
    pub request_count: u64,
    /// Input tokens.
    pub input_tokens: u64,
    /// Output tokens.
    pub output_tokens: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read_tokens: u64,
    /// Input tokens written to the prompt cache.
    pub cache_write_tokens: u64,
    /// Reasoning tokens.
    pub reasoning_tokens: u64,
    /// Spend, in dollars.
    pub total_cost: f64,
    /// Requests that hit the prompt cache.
    pub cache_hit_requests: f64,
    /// Requests that failed.
    pub failed_requests: f64,
    /// The p90 time to first token times the requests it describes.
    pub ttft_weighted: f64,
    /// The requests `ttft_weighted` describes.
    pub ttft_requests: u64,
    /// The p90 tokens per second times the requests it describes.
    pub tps_weighted: f64,
    /// The requests `tps_weighted` describes.
    pub tps_requests: u64,
}

impl Totals {
    /// Input, output and cache tokens.
    #[must_use]
    pub const fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    /// Adds another total into this one.
    pub fn add(&mut self, other: &Self) {
        self.request_count = self.request_count.saturating_add(other.request_count);
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(other.cache_read_tokens);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(other.cache_write_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(other.reasoning_tokens);
        self.total_cost += other.total_cost;
        self.cache_hit_requests += other.cache_hit_requests;
        self.failed_requests += other.failed_requests;
        self.ttft_weighted += other.ttft_weighted;
        self.ttft_requests = self.ttft_requests.saturating_add(other.ttft_requests);
        self.tps_weighted += other.tps_weighted;
        self.tps_requests = self.tps_requests.saturating_add(other.tps_requests);
    }

    /// Percent of requests that hit the cache, or `None` without requests.
    #[must_use]
    pub fn cache_hit_pct(&self) -> Option<f64> {
        percent_of(self.cache_hit_requests, self.request_count)
    }

    /// Percent of requests that failed, or `None` without requests.
    #[must_use]
    pub fn error_pct(&self) -> Option<f64> {
        percent_of(self.failed_requests, self.request_count)
    }

    /// The request-weighted p90 time to first token.
    #[must_use]
    pub fn p90_ttft_ms(&self) -> Option<f64> {
        (self.ttft_requests != 0).then(|| self.ttft_weighted / self.ttft_requests as f64)
    }

    /// The request-weighted p90 tokens per second.
    #[must_use]
    pub fn p90_tps(&self) -> Option<f64> {
        (self.tps_requests != 0).then(|| self.tps_weighted / self.tps_requests as f64)
    }

    /// Whether every amount is finite and not negative.
    #[must_use]
    pub fn valid(&self) -> bool {
        [
            self.total_cost,
            self.cache_hit_requests,
            self.failed_requests,
            self.ttft_weighted,
            self.tps_weighted,
        ]
        .iter()
        .all(|v| v.is_finite() && *v >= 0.0)
    }
}

fn percent_of(part: f64, whole: u64) -> Option<f64> {
    (whole != 0).then(|| (part / whole as f64 * 100.0).min(100.0))
}

/// One model's usage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelRow {
    /// The model, as AI Gateway names it.
    pub model: String,
    /// Its usage.
    pub totals: Totals,
}

impl ModelRow {
    pub(crate) fn valid(&self) -> bool {
        json::text_within(&self.model, MAX_MODEL_NAME_BYTES) && self.totals.valid()
    }
}

/// How often a budget starts over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshPeriod {
    /// Every UTC day.
    Daily,
    /// Every week.
    Weekly,
    /// Every calendar month.
    Monthly,
    /// Never.
    None,
}

impl RefreshPeriod {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "daily" => Self::Daily,
            "weekly" => Self::Weekly,
            "monthly" => Self::Monthly,
            "none" => Self::None,
            _ => return None,
        })
    }

    /// The day a budget with this period next starts over, when known.
    #[must_use]
    pub const fn reset_day(self, today: UtcDay) -> Option<UtcDay> {
        match self {
            Self::Daily => Some(today.plus(1)),
            Self::Monthly => Some(today.next_month_start()),
            Self::Weekly | Self::None => None,
        }
    }
}

/// A member's spending budget.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Budget {
    /// The limit, in dollars.
    pub limit: f64,
    /// Spent so far this period, in dollars.
    pub spent: f64,
    /// How often it starts over.
    pub period: RefreshPeriod,
}

impl Budget {
    pub(crate) fn valid(&self) -> bool {
        [self.limit, self.spent].iter().all(|v| v.is_finite() && *v >= 0.0)
    }
}

/// The report path asked of AI Gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestPath(String);

impl RequestPath {
    pub(crate) fn new(path: String) -> Self {
        Self(path)
    }

    /// The path and query.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RequestPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The `/v1/report` path for per-model usage over the days `first..=last`,
/// or `None` for a scope that does not read AI Gateway reports.
#[must_use]
pub fn report_path(scope: Scope, first: UtcDay, last: UtcDay) -> Option<RequestPath> {
    let filter = match scope {
        Scope::Member => "metered_scope=user",
        Scope::ApiKey => "api_key_id=self",
        Scope::Codex | Scope::Grok | Scope::Local => return None,
    };
    Some(RequestPath(format!(
        "/v1/report?start_date={first}&end_date={last}&group_by=model&{filter}"
    )))
}

/// The `usage-report` path that carries a member's budget.
#[must_use]
pub fn budget_path(team: &str, day: UtcDay) -> RequestPath {
    RequestPath(format!(
        "/ai-gateway/usage-report?teamId={team}&scope=user&start={day}&end={day}"
    ))
}

/// Parses a `/v1/report?group_by=model` body: rows for one model summed, the
/// highest cost first.
///
/// # Errors
///
/// [`ParseError`] for anything that is not a well-formed report.
pub fn parse_model_rows(body: &[u8]) -> Result<Vec<ModelRow>, ParseError> {
    let root = json::parse_object(body, MAX_BODY_BYTES)?;
    let Some(Value::Array(results)) = root.get("results") else {
        return Err(ParseError);
    };
    let mut rows: Vec<ModelRow> = Vec::new();
    for item in results {
        let Value::Object(item) = item else {
            return Err(ParseError);
        };
        let Some(Value::String(model)) = item.get("model") else {
            return Err(ParseError);
        };
        if !json::text_within(model, MAX_MODEL_NAME_BYTES) {
            return Err(ParseError);
        }
        let totals = row_totals(item)?;
        if !totals.valid() {
            return Err(ParseError);
        }
        if let Some(row) = rows.iter_mut().find(|row| &row.model == model) {
            row.totals.add(&totals);
            if !row.totals.valid() {
                return Err(ParseError);
            }
            continue;
        }
        if rows.len() == MAX_MODELS {
            return Err(ParseError);
        }
        rows.push(ModelRow {
            model: model.clone(),
            totals,
        });
    }
    sort_by_cost(&mut rows);
    Ok(rows)
}

fn row_totals(item: &Object) -> Result<Totals, ParseError> {
    let requests = count(item.get("request_count"))?;
    let requests_f = requests as f64;
    let hit_pct = optional_number(item.get("cache_hit_pct"))?;
    let failure_pct = optional_number(item.get("http_failure_pct"))?.unwrap_or(0.0)
        + optional_number(item.get("malformed_response_pct"))?.unwrap_or(0.0);
    let ttft = optional_number(item.get("p90_ttft_ms"))?;
    let tps = optional_number(item.get("p90_tps"))?;
    Ok(Totals {
        request_count: requests,
        input_tokens: count(item.get("input_tokens"))?,
        output_tokens: count(item.get("output_tokens"))?,
        cache_read_tokens: count(item.get("cached_input_tokens"))?,
        cache_write_tokens: count(item.get("cache_creation_input_tokens"))?,
        reasoning_tokens: count(item.get("reasoning_tokens"))?,
        total_cost: json::finite_at_least_zero(item.get("total_cost").ok_or(ParseError)?)?,
        cache_hit_requests: hit_pct.unwrap_or(0.0) / 100.0 * requests_f,
        failed_requests: failure_pct / 100.0 * requests_f,
        ttft_weighted: ttft.map_or(0.0, |v| v * requests_f),
        ttft_requests: if ttft.is_some() { requests } else { 0 },
        tps_weighted: tps.map_or(0.0, |v| v * requests_f),
        tps_requests: if tps.is_some() { requests } else { 0 },
    })
}

/// Sorts rows by cost, highest first, then by model.
pub(crate) fn sort_by_cost(rows: &mut [ModelRow]) {
    rows.sort_by(|a, b| {
        b.totals
            .total_cost
            .total_cmp(&a.totals.total_cost)
            .then_with(|| a.model.cmp(&b.model))
    });
}

pub(crate) fn sort_by_tokens(rows: &mut [ModelRow]) {
    rows.sort_by(|a, b| {
        b.totals
            .total_tokens()
            .cmp(&a.totals.total_tokens())
            .then_with(|| a.model.cmp(&b.model))
    });
}

/// Parses the budget out of a `usage-report` body, or `None` when the member
/// has none.
///
/// # Errors
///
/// [`ParseError`] for anything that is not a well-formed report.
pub fn parse_budget(body: &[u8]) -> Result<Option<Budget>, ParseError> {
    let root = json::parse_object(body, MAX_BODY_BYTES)?;
    let Some(users) = root.get("users") else {
        return Ok(None);
    };
    let Value::Array(users) = users else {
        return Err(ParseError);
    };
    let Some(user) = users.first() else {
        return Ok(None);
    };
    let Value::Object(user) = user else {
        return Err(ParseError);
    };
    let budget = match user.get("budget") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(budget)) => budget,
        Some(_) => return Err(ParseError),
    };
    let Some(Value::String(period)) = budget.get("refreshPeriod") else {
        return Err(ParseError);
    };
    Ok(Some(Budget {
        limit: json::finite_at_least_zero(budget.get("limitAmount").ok_or(ParseError)?)?,
        spent: json::finite_at_least_zero(budget.get("currentSpend").ok_or(ParseError)?)?,
        period: RefreshPeriod::parse(period).ok_or(ParseError)?,
    }))
}

fn count(value: Option<&Value>) -> Result<u64, ParseError> {
    match value {
        None | Some(Value::Null) => Ok(0),
        Some(value) => match json::num(value).ok_or(ParseError)? {
            Num::Int(i) => u64::try_from(i).map_err(|_| ParseError),
            Num::Float(f) if f.is_finite() && (0.0..=1e18).contains(&f) => Ok(f as u64),
            Num::Float(_) => Err(ParseError),
        },
    }
}

fn optional_number(value: Option<&Value>) -> Result<Option<f64>, ParseError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => json::finite_at_least_zero(value).map(Some),
    }
}

#[cfg(test)]
mod tests;
