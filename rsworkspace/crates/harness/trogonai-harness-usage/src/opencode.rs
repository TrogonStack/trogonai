//! OpenCode Go plan limits: the request and the parser for
//! `GET {inference}/go/v1/usage`.
//!
//! Go allows a share of its monthly allowance in each 5-hour window and each
//! week, and the whole of it across the month. The endpoint answers one
//! meter per limit:
//!
//! ```json
//! {"usage": {"rolling": {"status": "ok", "percent": 30, "resetsAt": "2026-11-21T15:00:00.000Z"},
//!            "weekly":  {...}, "monthly": {...}}}
//! ```
//!
//! Each meter becomes a [`codex::Limit`] with one window, so `/usage` draws
//! them with the same table a ChatGPT plan's limits use. Pure apart from
//! [`PlanUsage::http`]; the caller owns the I/O.

use std::collections::BTreeSet;

use serde_json::Value;
use trogonai_harness_host::HttpRequest;
use trogonai_harness_types::GatewayTimestamp;
use trogonai_harness_types::gateway::Credential as Bearer;

use crate::ParseError;
use crate::codex::{Limit, Window};
use crate::json::{finite_at_least_zero, parse_object};

mod constants;
pub use constants::{MAX_BODY_BYTES, WARN_PERCENT};
use constants::{METERS, MINUTES_PER_DAY, MS_PER_MINUTE, USER_AGENT};

/// Where a provider's plan limits are read, and the key that reads them.
#[derive(Debug, Clone)]
pub struct PlanUsage {
    url: String,
    bearer: Bearer,
}

impl PlanUsage {
    /// Reads the limits at `url` with `bearer`.
    ///
    /// `url` comes from a validated provider definition, which already sends
    /// the same key to the same host for every turn.
    #[must_use]
    pub const fn new(url: String, bearer: Bearer) -> Self {
        Self { url, bearer }
    }

    /// Where the limits are read.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The request, which never follows a redirect so the key stays with the
    /// host it was meant for.
    #[must_use]
    pub fn http(&self) -> HttpRequest {
        HttpRequest::get(self.url.clone())
            .unredirected()
            .header("user-agent", USER_AGENT)
            .header("accept", "application/json")
            .header("accept-encoding", "identity")
            .header("authorization", format!("Bearer {}", self.bearer.expose()))
    }
}

/// Reads the usage endpoint's body into one limit per meter it reports.
///
/// A meter the answer leaves out is not shown; an answer with none of them
/// is not a usage report.
///
/// # Errors
///
/// [`ParseError`] when the body is not JSON, has no `usage` object, a meter
/// is malformed, or no meter is present.
pub fn parse(body: &[u8]) -> Result<Vec<Limit>, ParseError> {
    let root = parse_object(body, MAX_BODY_BYTES)?;
    let usage = root.get("usage").and_then(Value::as_object).ok_or(ParseError)?;
    let mut limits = Vec::with_capacity(METERS.len());
    for (key, name, window_seconds) in METERS {
        let Some(meter) = usage.get(key) else {
            continue;
        };
        limits.push(meter_limit(meter, name, window_seconds)?);
    }
    if limits.is_empty() {
        return Err(ParseError);
    }
    Ok(limits)
}

fn meter_limit(meter: &Value, name: &str, window_seconds: i64) -> Result<Limit, ParseError> {
    let meter = meter.as_object().ok_or(ParseError)?;
    let used_percent = finite_at_least_zero(meter.get("percent").ok_or(ParseError)?)?.min(100.0);
    let reached = match meter.get("status").and_then(Value::as_str) {
        Some("rate-limited") => true,
        Some(_) => false,
        None => return Err(ParseError),
    };
    // A reset time the endpoint garbles is left blank rather than failing
    // the whole report: the percentages still answer the question.
    let resets_at_ms = meter
        .get("resetsAt")
        .and_then(Value::as_str)
        .and_then(|text| GatewayTimestamp::parse(text).ok())
        .map(GatewayTimestamp::as_millis);
    Ok(Limit {
        name: name.to_owned(),
        reached,
        primary: Some(Window {
            used_percent,
            window_seconds,
            resets_at_ms,
        }),
        secondary: None,
    })
}

/// How far through a window a warning says the plan is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PlanWarningLevel {
    /// At least [`WARN_PERCENT`] used, still serving turns.
    Approaching,
    /// The provider refuses turns until the window resets.
    Reached,
}

/// One window a warning is due for.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanWarning {
    /// The window's name: `5h`, `weekly` or `monthly`.
    pub name: String,
    /// How far through it the plan is.
    pub level: PlanWarningLevel,
    /// The share used, `0..=100`.
    pub used_percent: f64,
    /// When the window resets, in Unix milliseconds, when the provider said.
    pub resets_at_ms: Option<i64>,
}

impl PlanWarning {
    /// The line shown to the user, with the reset counted from `now_ms`.
    #[must_use]
    pub fn describe(&self, now_ms: i64) -> String {
        let resets = self.resets_at_ms.map(|at| reset_phrase(at.saturating_sub(now_ms)));
        match (self.level, resets) {
            (PlanWarningLevel::Reached, Some(resets)) => format!(
                "OpenCode Go {} limit reached; turns will be refused until it resets {resets}",
                self.name
            ),
            (PlanWarningLevel::Reached, None) => format!(
                "OpenCode Go {} limit reached; turns will be refused until it resets",
                self.name
            ),
            (PlanWarningLevel::Approaching, Some(resets)) => format!(
                "OpenCode Go {} limit is {:.0}% used; resets {resets}",
                self.name, self.used_percent
            ),
            (PlanWarningLevel::Approaching, None) => {
                format!("OpenCode Go {} limit is {:.0}% used", self.name, self.used_percent)
            }
        }
    }
}

/// The status-line segment for the fullest window in `limits`: a reached
/// window first, then the one with the largest share used, e.g.
/// `Go 5h 30%, resets in 2h 13m` or `Go weekly limit reached, resets in 3d 4h`.
/// `None` when no window reports a share.
#[must_use]
pub fn status_segment(limits: &[Limit], now_ms: i64) -> Option<String> {
    let (limit, window) = limits
        .iter()
        .filter_map(|limit| limit.primary.as_ref().map(|window| (limit, window)))
        .max_by(|(a, wa), (b, wb)| {
            a.reached
                .cmp(&b.reached)
                .then(wa.used_percent.total_cmp(&wb.used_percent))
        })?;
    let used = if limit.reached {
        format!("Go {} limit reached", limit.name)
    } else {
        format!("Go {} {:.0}%", limit.name, window.used_percent)
    };
    Some(match window.resets_at_ms {
        Some(at) => format!("{used}, resets {}", reset_phrase(at.saturating_sub(now_ms))),
        None => used,
    })
}

/// `in 12m`, `in 2h 13m`, `in 3d 4h`, `now`: the wording `/usage` uses.
fn reset_phrase(ms: i64) -> String {
    let minutes = ms.saturating_add(MS_PER_MINUTE - 1).div_euclid(MS_PER_MINUTE);
    if minutes <= 0 {
        "now".to_owned()
    } else if minutes < 60 {
        format!("in {minutes}m")
    } else if minutes < MINUTES_PER_DAY {
        format!("in {}h {}m", minutes / 60, minutes % 60)
    } else {
        format!(
            "in {}d {}h",
            minutes / MINUTES_PER_DAY,
            (minutes % MINUTES_PER_DAY) / 60
        )
    }
}

/// Which warnings were already shown, so each is shown once per window.
///
/// A window's period is told apart by when it resets: a new reset time is a
/// new period, and warns again. A window whose reset time is unknown warns
/// once per level for as long as this lives.
#[derive(Debug, Clone, Default)]
pub struct PlanWarnings {
    seen: BTreeSet<(String, Option<i64>, PlanWarningLevel)>,
}

impl PlanWarnings {
    /// The warnings `limits` call for that were not shown before, marking
    /// them shown.
    ///
    /// A reached window warns as reached, never also as approaching, and once
    /// it warned as reached it does not warn as approaching in that period.
    pub fn new_warnings(&mut self, limits: &[Limit]) -> Vec<PlanWarning> {
        let mut due = Vec::new();
        for limit in limits {
            let Some(window) = limit.primary.as_ref() else {
                continue;
            };
            let level = if limit.reached {
                PlanWarningLevel::Reached
            } else if window.used_percent >= WARN_PERCENT {
                PlanWarningLevel::Approaching
            } else {
                continue;
            };
            let period = (limit.name.clone(), window.resets_at_ms);
            let reached_seen = self
                .seen
                .contains(&(period.0.clone(), period.1, PlanWarningLevel::Reached));
            if reached_seen || !self.seen.insert((period.0, period.1, level)) {
                continue;
            }
            due.push(PlanWarning {
                name: limit.name.clone(),
                level,
                used_percent: window.used_percent,
                resets_at_ms: window.resets_at_ms,
            });
        }
        due
    }
}

#[cfg(test)]
mod tests;
