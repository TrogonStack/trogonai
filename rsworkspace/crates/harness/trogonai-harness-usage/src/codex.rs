//! Codex (ChatGPT plan) usage: the request paths and the parsers for
//! `GET chatgpt.com/backend-api/wham/usage` (limits and credits),
//! `wham/profiles/me` (token activity) and
//! `wham/usage/daily-token-usage-breakdown` (usage by model and surface).
//! Pure; the caller owns all I/O. A ChatGPT plan is rate-limited rather than
//! billed, so its usage is tokens, shares of usage and limit windows.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use trogonai_harness_types::time::UnixMillis;

use crate::ParseError;
use crate::day::UtcDay;
use crate::json::{self, Num};
use crate::report::RequestPath;

mod constants;
pub use constants::{
    BREAKDOWN_MAX_BODY_BYTES, BREAKDOWN_PATH, PROFILE_MAX_BODY_BYTES, PROFILE_PATH, USAGE_MAX_BODY_BYTES, USAGE_PATH,
};
use constants::{MAX_DAYS, MAX_LIMITS, MAX_SHARES, MAX_TEXT_BYTES};

/// One limit window: how much of it is used and when it starts over.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// How much of the window is used, 0 through 100.
    pub used_percent: f64,
    /// The window's length, in seconds.
    pub window_seconds: i64,
    /// When the window starts over, in Unix milliseconds.
    pub resets_at_ms: Option<i64>,
}

/// A named limit with up to two windows (Codex: about 5 hours and a week).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    /// The limit's name, for example `codex` or `code review`.
    pub name: String,
    /// Whether the limit is currently exhausted.
    pub reached: bool,
    /// The shorter window.
    pub primary: Option<Window>,
    /// The longer window.
    pub secondary: Option<Window>,
}

/// Spend-based credits, alongside the rate limits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Credits {
    /// Whether the account has any credits at all.
    pub has_credits: bool,
    /// Whether credits are unlimited.
    pub unlimited: bool,
    /// The balance as ChatGPT reports it, when it reports one.
    pub balance: Option<String>,
}

/// Tokens on one UTC day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Day {
    /// The day the tokens were used.
    pub day: UtcDay,
    /// Tokens used that day.
    pub tokens: u64,
}

/// The account's Codex activity. ChatGPT computes it once a day (`as_of_day`)
/// and may leave out any number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// The account's display name, when ChatGPT reports one.
    pub name: Option<String>,
    /// The day ChatGPT's stats were computed as of.
    pub as_of_day: Option<UtcDay>,
    /// Tokens used over the account's whole history.
    pub lifetime_tokens: Option<u64>,
    /// Tokens used on the busiest day ChatGPT has seen.
    pub peak_day_tokens: Option<u64>,
    /// The longest single turn, in seconds.
    pub longest_turn_seconds: Option<u64>,
    /// Consecutive days of use, up to today.
    pub streak_days: Option<u64>,
    /// The longest streak ever reached.
    pub best_streak_days: Option<u64>,
    /// Chats started over the account's whole history.
    pub chats: Option<u64>,
    /// The share of turns run in fast mode, 0 through 100.
    pub fast_mode_percent: Option<f64>,
    /// The most used reasoning effort.
    pub reasoning: Option<String>,
    /// That effort's share of turns, 0 through 100.
    pub reasoning_percent: Option<f64>,
    /// The most recent daily buckets, oldest first.
    pub days: Vec<Day>,
}

impl Profile {
    /// Tokens from `first` through `last`; `None` without daily data or when
    /// ChatGPT's stats end before `first`.
    #[must_use]
    pub fn tokens_between(&self, first: UtcDay, last: UtcDay) -> Option<u64> {
        if self.days.is_empty() {
            return None;
        }
        if let Some(as_of) = self.as_of_day
            && as_of < first
        {
            return None;
        }
        let mut sum: u64 = 0;
        for d in &self.days {
            if d.day >= first && d.day <= last {
                sum = sum.saturating_add(d.tokens);
            }
        }
        Some(sum)
    }

    /// Whether every field is in range, for data read back from disk.
    #[must_use]
    pub fn valid(&self) -> bool {
        if self.days.len() > MAX_DAYS {
            return false;
        }
        for t in [self.name.as_deref(), self.reasoning.as_deref()].into_iter().flatten() {
            if t.is_empty() || t.len() > MAX_TEXT_BYTES {
                return false;
            }
        }
        for pct in [self.fast_mode_percent, self.reasoning_percent].into_iter().flatten() {
            if !pct.is_finite() || !(0.0..=100.0).contains(&pct) {
                return false;
            }
        }
        true
    }
}

/// One model at one speed (`standard`, `fast`) on one day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelValue {
    /// The model's name.
    pub model: String,
    /// `standard` or `fast`.
    pub speed: String,
    /// The share of that day's weighted usage this model and speed used.
    pub value: f64,
}

/// Usage from one surface (the CLI, the desktop app, ...) on one day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SurfaceValue {
    /// The surface's key, as ChatGPT reports it.
    pub surface: String,
    /// The share of that day's weighted usage this surface used.
    pub value: f64,
}

/// One day's models and surfaces from a breakdown response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BreakdownDay {
    /// The day the usage happened.
    pub day: UtcDay,
    /// Models used that day.
    pub models: Vec<ModelValue>,
    /// Surfaces used that day.
    pub surfaces: Vec<SurfaceValue>,
}

/// A model's or surface's share of a period's usage.
#[derive(Debug, Clone, PartialEq)]
pub struct Share {
    /// The model's or surface's name.
    pub name: String,
    /// For models: `standard` or `fast`. Empty for surfaces.
    pub speed: String,
    /// The share of the period's usage, 0 through 100.
    pub percent: f64,
}

/// Daily usage by model and by surface. ChatGPT reports relative values:
/// the days in one response share a scale on which the busiest is 100,
/// weighted the way credits count (fast mode counts more). Only shares
/// within one response mean anything, so shares are all this offers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Breakdown {
    /// Oldest first.
    pub days: Vec<BreakdownDay>,
}

impl Breakdown {
    /// Whether every field is in range, for data read back from disk.
    #[must_use]
    pub fn valid(&self) -> bool {
        if self.days.len() > MAX_DAYS {
            return false;
        }
        for d in &self.days {
            if d.models.len() > MAX_SHARES || d.surfaces.len() > MAX_SHARES {
                return false;
            }
            for m in &d.models {
                if !short_text(&m.model) || !short_text(&m.speed) || !valid_value(m.value) {
                    return false;
                }
            }
            for s in &d.surfaces {
                if !short_text(&s.surface) || !valid_value(s.value) {
                    return false;
                }
            }
        }
        true
    }

    /// Each model and speed's share from `first` through `last`, largest
    /// first; empty when nothing was used.
    #[must_use]
    pub fn model_shares(&self, first: UtcDay, last: UtcDay) -> Vec<Share> {
        let mut shares: Vec<Share> = Vec::new();
        for d in &self.days {
            if d.day < first || d.day > last {
                continue;
            }
            for m in &d.models {
                tally(&mut shares, &m.model, &m.speed, m.value);
            }
        }
        finish(shares)
    }

    /// Each surface's share under its readable name, largest first.
    #[must_use]
    pub fn surface_shares(&self, first: UtcDay, last: UtcDay) -> Vec<Share> {
        let mut shares: Vec<Share> = Vec::new();
        for d in &self.days {
            if d.day < first || d.day > last {
                continue;
            }
            for s in &d.surfaces {
                tally(&mut shares, surface_label(&s.surface), "", s.value);
            }
        }
        finish(shares)
    }
}

fn short_text(t: &str) -> bool {
    !t.is_empty() && t.len() <= MAX_TEXT_BYTES
}

fn valid_value(v: f64) -> bool {
    v.is_finite() && v >= 0.0
}

fn tally(shares: &mut Vec<Share>, name: &str, speed: &str, value: f64) {
    if let Some(s) = shares.iter_mut().find(|s| s.name == name && s.speed == speed) {
        s.percent += value;
        return;
    }
    if shares.len() == MAX_SHARES {
        return;
    }
    shares.push(Share {
        name: name.to_string(),
        speed: speed.to_string(),
        percent: value,
    });
}

/// Turns tallies into percentages of their total, drops zeros, and sorts
/// largest first, then by name and speed so ties keep their order.
fn finish(mut shares: Vec<Share>) -> Vec<Share> {
    let total: f64 = shares.iter().map(|s| s.percent).sum();
    if total <= 0.0 {
        return Vec::new();
    }
    shares.retain(|s| s.percent > 0.0);
    for s in &mut shares {
        s.percent = s.percent / total * 100.0;
    }
    shares.sort_by(|a, b| {
        b.percent
            .total_cmp(&a.percent)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.speed.cmp(&b.speed))
    });
    shares
}

/// `33.5%`, or `<0.1%` for a sliver that would round to zero.
#[must_use]
pub fn format_share(percent: f64) -> String {
    if percent > 0.0 && percent < 0.05 {
        return "<0.1%".to_string();
    }
    format!("{percent:.1}%")
}

/// A readable name for one of ChatGPT's surface keys; work and personal
/// variants share one name, so their usage adds up.
#[must_use]
pub fn surface_label(key: &str) -> &str {
    match key {
        "desktop_app" | "work_desktop" => "desktop app",
        "work_web" => "web",
        "work_mobile" => "mobile",
        "vscode" => "vs code",
        "github_code_review" => "code review",
        "agent_identity" => "agents",
        "unknown" => "other",
        _ => key,
    }
}

/// `BREAKDOWN_PATH?start_date=YYYY-MM-DD`: `first` through today.
#[must_use]
pub fn breakdown_path(first: UtcDay) -> RequestPath {
    RequestPath::new(format!("{BREAKDOWN_PATH}?start_date={first}"))
}

/// The account's Codex usage: its plan, limits, credits and, once fetched,
/// its token activity and usage breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// The ChatGPT plan, for example `plus`, `pro` or `business`.
    pub plan: String,
    /// The Codex limit first, then code review, then any others.
    pub limits: Vec<Limit>,
    /// Spend-based credits, when the plan has any.
    pub credits: Option<Credits>,
    /// Whether the account has reached its spend limit.
    pub spend_limit_reached: bool,
    /// Token activity, when `wham/profiles/me` answered.
    pub profile: Option<Profile>,
    /// Usage by model and surface, when the breakdown answered.
    pub breakdown: Option<Breakdown>,
}

impl Usage {
    /// Whether any limit has a window to show.
    #[must_use]
    pub fn has_windows(&self) -> bool {
        self.limits
            .iter()
            .any(|limit| limit.primary.is_some() || limit.secondary.is_some())
    }

    /// Whether every field is in range, for data read back from disk.
    #[must_use]
    pub fn valid(&self) -> bool {
        if self.plan.is_empty() || self.plan.len() > MAX_TEXT_BYTES || self.limits.len() > MAX_LIMITS {
            return false;
        }
        for limit in &self.limits {
            if limit.name.is_empty() || limit.name.len() > MAX_TEXT_BYTES {
                return false;
            }
            for window in limit.primary.iter().chain(limit.secondary.iter()) {
                if !window.used_percent.is_finite() || window.used_percent < 0.0 || window.window_seconds < 0 {
                    return false;
                }
            }
        }
        if let Some(credits) = &self.credits
            && let Some(balance) = &credits.balance
            && balance.len() > MAX_TEXT_BYTES
        {
            return false;
        }
        if let Some(profile) = &self.profile
            && !profile.valid()
        {
            return false;
        }
        if let Some(breakdown) = &self.breakdown
            && !breakdown.valid()
        {
            return false;
        }
        true
    }
}

/// Parses a `wham/usage` body. `now` turns `reset_after_seconds` into a time
/// when `reset_at` is missing.
///
/// # Errors
///
/// [`ParseError`] for anything that is not a well-formed usage response.
pub fn parse(body: &[u8], now: UnixMillis) -> Result<Usage, ParseError> {
    let root = json::parse_object(body, USAGE_MAX_BODY_BYTES)?;
    let plan = text(root.get("plan_type").ok_or(ParseError)?)?.to_string();

    let mut limits: Vec<Limit> = Vec::new();
    if let Some(limit) = limit_of(root.get("rate_limit"), "codex", now)? {
        limits.push(limit);
    }
    if let Some(limit) = limit_of(root.get("code_review_rate_limit"), "code review", now)? {
        limits.push(limit);
    }
    match root.get("additional_rate_limits") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                let Value::Object(item) = item else {
                    return Err(ParseError);
                };
                if limits.len() == MAX_LIMITS {
                    break;
                }
                let name = text(item.get("limit_name").ok_or(ParseError)?)?.to_string();
                if let Some(limit) = limit_of(item.get("rate_limit"), &name, now)? {
                    limits.push(limit);
                }
            }
        }
        Some(_) => return Err(ParseError),
    }

    let mut credits: Option<Credits> = None;
    match root.get("credits") {
        None | Some(Value::Null) => {}
        Some(Value::Object(o)) => {
            let balance = match o.get("balance") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => {
                    if json::text_within(s, MAX_TEXT_BYTES) {
                        Some(s.clone())
                    } else {
                        return Err(ParseError);
                    }
                }
                Some(v @ Value::Number(_)) => Some(format!("{}", number(v)?)),
                Some(_) => return Err(ParseError),
            };
            credits = Some(Credits {
                has_credits: flag(o.get("has_credits"))?,
                unlimited: flag(o.get("unlimited"))?,
                balance,
            });
        }
        Some(_) => return Err(ParseError),
    }

    let mut spend_limit_reached = false;
    match root.get("spend_control") {
        None | Some(Value::Null) => {}
        Some(Value::Object(o)) => spend_limit_reached = flag(o.get("reached"))?,
        Some(_) => return Err(ParseError),
    }

    let usage = Usage {
        plan,
        limits,
        credits,
        spend_limit_reached,
        profile: None,
        breakdown: None,
    };
    if !usage.valid() {
        return Err(ParseError);
    }
    Ok(usage)
}

/// A `RateLimitStatusDetails` object, or `None` when absent.
fn limit_of(value: Option<&Value>, name: &str, now: UnixMillis) -> Result<Option<Limit>, ParseError> {
    let v = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => v,
    };
    let Value::Object(o) = v else {
        return Err(ParseError);
    };
    Ok(Some(Limit {
        name: name.to_string(),
        reached: flag(o.get("limit_reached"))?,
        primary: window_of(o.get("primary_window"), now)?,
        secondary: window_of(o.get("secondary_window"), now)?,
    }))
}

fn window_of(value: Option<&Value>, now: UnixMillis) -> Result<Option<Window>, ParseError> {
    let v = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => v,
    };
    let Value::Object(o) = v else {
        return Err(ParseError);
    };
    let used_percent = number(o.get("used_percent").ok_or(ParseError)?)?;
    let seconds = number(o.get("limit_window_seconds").ok_or(ParseError)?)?;
    let reset_at = match o.get("reset_at") {
        None | Some(Value::Null) => None,
        Some(r) => Some(number(r)?),
    };
    let reset_after = match o.get("reset_after_seconds") {
        None | Some(Value::Null) => None,
        Some(r) => Some(number(r)?),
    };
    let resets_at_ms = if let Some(at) = reset_at {
        Some((at * 1000.0) as i64)
    } else {
        reset_after.map(|after| now.as_millis() + (after * 1000.0) as i64)
    };
    Ok(Some(Window {
        used_percent,
        window_seconds: seconds as i64,
        resets_at_ms,
    }))
}

/// Parses a `wham/profiles/me` body.
///
/// # Errors
///
/// [`ParseError`] for anything that is not a well-formed profile response.
pub fn parse_profile(body: &[u8]) -> Result<Profile, ParseError> {
    let root = json::parse_object(body, PROFILE_MAX_BODY_BYTES)?;
    let Some(Value::Object(stats)) = root.get("stats") else {
        return Err(ParseError);
    };

    let mut profile = Profile {
        name: None,
        as_of_day: None,
        lifetime_tokens: count(stats.get("lifetime_tokens"))?,
        peak_day_tokens: count(stats.get("peak_daily_tokens"))?,
        longest_turn_seconds: count(stats.get("longest_running_turn_sec"))?,
        streak_days: count(stats.get("current_streak_days"))?,
        best_streak_days: count(stats.get("longest_streak_days"))?,
        chats: count(stats.get("total_threads"))?,
        fast_mode_percent: share(stats.get("fast_mode_usage_percentage"))?,
        reasoning: optional_text(stats.get("most_used_reasoning_effort"))?.map(str::to_string),
        reasoning_percent: share(stats.get("most_used_reasoning_effort_percentage"))?,
        days: Vec::new(),
    };

    if let Some(Value::Object(who)) = root.get("profile") {
        profile.name = match optional_text(who.get("display_name"))? {
            Some(s) => Some(s.to_string()),
            None => optional_text(who.get("username"))?.map(str::to_string),
        };
    }
    if let Some(Value::Object(meta)) = root.get("metadata")
        && let Some(Value::String(as_of)) = meta.get("stats_as_of")
    {
        profile.as_of_day = crate::day::parse_date(as_of);
    }

    match stats.get("daily_usage_buckets") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            let mut days: Vec<Day> = Vec::new();
            for item in items {
                let Value::Object(item) = item else {
                    return Err(ParseError);
                };
                let Some(Value::String(date)) = item.get("start_date") else {
                    return Err(ParseError);
                };
                let day = crate::day::parse_date(date).ok_or(ParseError)?;
                let tokens = count(item.get("tokens"))?.unwrap_or(0);
                days.push(Day { day, tokens });
            }
            days.sort_by_key(|d| d.day);
            let keep_from = days.len().saturating_sub(MAX_DAYS);
            profile.days = days.split_off(keep_from);
        }
        Some(_) => return Err(ParseError),
    }

    if !profile.valid() {
        return Err(ParseError);
    }
    Ok(profile)
}

/// Parses a `daily-token-usage-breakdown` body, keeping the newest days.
///
/// # Errors
///
/// [`ParseError`] for anything that is not a well-formed breakdown response.
pub fn parse_breakdown(body: &[u8]) -> Result<Breakdown, ParseError> {
    let root = json::parse_object(body, BREAKDOWN_MAX_BODY_BYTES)?;
    let Some(Value::Array(data)) = root.get("data") else {
        return Err(ParseError);
    };

    let mut days: Vec<BreakdownDay> = Vec::new();
    for item in data {
        let Value::Object(o) = item else {
            return Err(ParseError);
        };
        let Some(Value::String(date)) = o.get("date") else {
            return Err(ParseError);
        };
        let day = crate::day::parse_date(date).ok_or(ParseError)?;

        let mut models: Vec<ModelValue> = Vec::new();
        match o.get("models") {
            None | Some(Value::Null) => {}
            Some(Value::Array(entries)) => {
                for entry in entries {
                    let Value::Object(entry) = entry else {
                        return Err(ParseError);
                    };
                    let Some(model) = optional_text(entry.get("model"))? else {
                        continue;
                    };
                    let speed = optional_text(entry.get("speed"))?.unwrap_or("standard");
                    let Some(credits) = entry.get("credits") else {
                        continue;
                    };
                    let value = number(credits)?;
                    if value == 0.0 || models.len() == MAX_SHARES {
                        continue;
                    }
                    models.push(ModelValue {
                        model: model.to_string(),
                        speed: speed.to_string(),
                        value,
                    });
                }
            }
            Some(_) => return Err(ParseError),
        }

        let mut surfaces: Vec<SurfaceValue> = Vec::new();
        match o.get("product_surface_usage_values") {
            None | Some(Value::Null) => {}
            Some(Value::Object(map)) => {
                for (key, value) in map {
                    let value = number(value)?;
                    if value == 0.0 || !short_text(key) || surfaces.len() == MAX_SHARES {
                        continue;
                    }
                    surfaces.push(SurfaceValue {
                        surface: key.clone(),
                        value,
                    });
                }
            }
            Some(_) => return Err(ParseError),
        }

        days.push(BreakdownDay { day, models, surfaces });
    }

    days.sort_by_key(|d| d.day);
    let keep_from = days.len().saturating_sub(MAX_DAYS);
    let breakdown = Breakdown {
        days: days.split_off(keep_from),
    };
    if !breakdown.valid() {
        return Err(ParseError);
    }
    Ok(breakdown)
}

/// A whole non-negative count, or `None` when absent.
fn count(value: Option<&Value>) -> Result<Option<u64>, ParseError> {
    let Some(v) = value else {
        return Ok(None);
    };
    if matches!(v, Value::Null) {
        return Ok(None);
    }
    let f = match json::num(v).ok_or(ParseError)? {
        Num::Int(i) => i as f64,
        Num::Float(f) => f,
    };
    if !f.is_finite() || !(0.0..=1e17).contains(&f) {
        return Err(ParseError);
    }
    Ok(Some(f as u64))
}

/// A percentage from 0 to 100, or `None` when absent.
fn share(value: Option<&Value>) -> Result<Option<f64>, ParseError> {
    let Some(v) = value else {
        return Ok(None);
    };
    if matches!(v, Value::Null) {
        return Ok(None);
    }
    let f = number(v)?;
    if f > 100.0 {
        return Err(ParseError);
    }
    Ok(Some(f))
}

/// Short text, or `None` when absent, empty or too long to show.
fn optional_text(value: Option<&Value>) -> Result<Option<&str>, ParseError> {
    let Some(v) = value else {
        return Ok(None);
    };
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok((!s.is_empty() && s.len() <= MAX_TEXT_BYTES).then_some(s.as_str())),
        _ => Err(ParseError),
    }
}

fn text(value: &Value) -> Result<&str, ParseError> {
    if let Value::String(s) = value
        && json::text_within(s, MAX_TEXT_BYTES)
    {
        return Ok(s);
    }
    Err(ParseError)
}

fn flag(value: Option<&Value>) -> Result<bool, ParseError> {
    match value {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(ParseError),
    }
}

/// A finite, non-negative number below a trillion.
fn number(value: &Value) -> Result<f64, ParseError> {
    let f = match json::num(value).ok_or(ParseError)? {
        Num::Int(i) => i as f64,
        Num::Float(f) => f,
    };
    if !f.is_finite() || !(0.0..=1e12).contains(&f) {
        return Err(ParseError);
    }
    Ok(f)
}

#[cfg(test)]
mod tests;
