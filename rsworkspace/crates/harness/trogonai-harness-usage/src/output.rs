//! `trogonai-agent usage`'s text and JSON documents for one snapshot.

use std::fmt::Write as _;

use serde::Serialize;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::local_time::LocalReading;
use trogonai_harness_types::time::UnixMillis;

use crate::codex;
use crate::credential::Unavailable;
use crate::dashboard::{Snapshot, Status};
use crate::fetch::Failure;
use crate::grok;
use crate::report::{RefreshPeriod, Scope, Totals};
use crate::view::Period;

/// The service a snapshot's numbers come from, as a person reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    AiGateway,
    Chatgpt,
    Grok,
    Local,
    /// The provider's plan-usage endpoint, read beside a local record.
    Plan,
}

impl Source {
    const fn of(scope: Option<Scope>) -> Self {
        match scope {
            Some(Scope::Codex) => Self::Chatgpt,
            Some(Scope::Grok) => Self::Grok,
            Some(Scope::Local) => Self::Local,
            Some(Scope::Member | Scope::ApiKey) | None => Self::AiGateway,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::AiGateway => "AI Gateway",
            Self::Chatgpt => "ChatGPT",
            Self::Grok => "Grok",
            Self::Local => "trogonai's local record",
            Self::Plan => "the provider's usage endpoint",
        }
    }

    const fn tag(self) -> &'static str {
        match self {
            Self::AiGateway => "ai_gateway",
            Self::Chatgpt => "chatgpt",
            Self::Grok => "grok",
            Self::Local => "local",
            Self::Plan => "plan",
        }
    }
}

/// One snapshot as `trogonai-agent usage` prints it, for one period.
#[derive(Debug, Clone, Copy)]
pub struct Document<'a> {
    snapshot: &'a Snapshot,
    period: Period,
}

impl<'a> Document<'a> {
    /// The document for `period` of `snapshot`.
    #[must_use]
    pub const fn new(snapshot: &'a Snapshot, period: Period) -> Self {
        Self { snapshot, period }
    }

    /// The text a person reads; anything a service sent is made safe to print.
    #[must_use]
    pub fn text(&self) -> String {
        match self.snapshot.scope {
            Some(Scope::Codex) => self.codex_text(),
            Some(Scope::Grok) => self.grok_text(),
            Some(Scope::Local) => self.local_text(),
            Some(Scope::Member | Scope::ApiKey) | None => self.gateway_text(),
        }
    }

    fn local_text(&self) -> String {
        let s = self.snapshot;
        let v = s.of(self.period);
        let mut out = String::new();
        let _ = writeln!(out, "Usage ({}, UTC) recorded locally by trogonai", v.period.label());
        write_safe(&mut out, &s.label);
        let charged = v.totals.total_cost > 0.0;
        out.push_str(if charged {
            ": this provider reports no usage, so these are the completions trogonai \
             recorded on this machine. Spend is what the provider said it charged.\n"
        } else {
            ": this provider reports no usage, so these are the completions trogonai \
             recorded on this machine. Spend is not tracked.\n"
        });
        if let Some(day) = s.recorded_since(self.period) {
            let _ = writeln!(
                out,
                "Recorded since {day}; earlier completions in this period were not recorded."
            );
        }
        if let Status::Failed(failure) = s.status {
            write_failure(&mut out, failure, Source::Local);
        }
        write_plan_limits(&mut out, s);
        let t = v.totals;
        if charged {
            let _ = writeln!(out, "Spend         ${:.4}", t.total_cost);
        }
        let _ = writeln!(out, "Requests      {}", t.request_count);
        let _ = writeln!(
            out,
            "Tokens        {} (input {} \u{b7} output {} \u{b7} reasoning {})",
            t.total_tokens(),
            t.input_tokens,
            t.output_tokens,
            t.reasoning_tokens
        );
        if !v.models.is_empty() {
            out.push_str("\nBy model\n");
            for model in &v.models {
                out.push_str("- ");
                write_safe(&mut out, &model.model);
                let _ = writeln!(
                    out,
                    "  {} requests  {} tokens",
                    model.totals.request_count,
                    model.totals.total_tokens()
                );
            }
        }
        out
    }

    fn gateway_text(&self) -> String {
        let s = self.snapshot;
        let v = s.of(self.period);
        let mut out = String::new();
        let _ = write!(out, "Usage ({}, UTC) from AI Gateway", v.period.label());
        if let Some(at) = v.fetched_at {
            write_local_clock(&mut out, ", updated ", at.as_millis());
        }
        out.push('\n');
        match s.status {
            Status::Ready | Status::Fetching => {}
            Status::Failed(failure) => write_failure(&mut out, failure, Source::AiGateway),
            Status::Unavailable(reason) => {
                out.push_str(unavailable_text(reason));
                out.push('\n');
            }
        }
        if let Some(b) = v.budget {
            let _ = writeln!(
                out,
                "Budget        ${:.2} of ${:.2}{}",
                b.spent,
                b.limit,
                match b.period {
                    RefreshPeriod::Daily => " today",
                    RefreshPeriod::Weekly => " this week",
                    RefreshPeriod::Monthly => " this month",
                    RefreshPeriod::None => "",
                }
            );
        }
        let t = v.totals;
        let _ = writeln!(
            out,
            "Spend         ${:.4}\nRequests      {}",
            t.total_cost, t.request_count
        );
        let _ = writeln!(
            out,
            "Tokens        {} (input {} \u{b7} output {} \u{b7} cache read {} \u{b7} cache write {} \u{b7} reasoning {})",
            t.total_tokens(),
            t.input_tokens,
            t.output_tokens,
            t.cache_read_tokens,
            t.cache_write_tokens,
            t.reasoning_tokens
        );
        if !v.models.is_empty() {
            out.push_str("\nBy model\n");
            for model in &v.models {
                out.push_str("- ");
                write_safe(&mut out, &model.model);
                let _ = writeln!(
                    out,
                    "  ${:.4}  {} requests  {} tokens",
                    model.totals.total_cost,
                    model.totals.request_count,
                    model.totals.total_tokens()
                );
            }
        }
        out
    }

    fn codex_text(&self) -> String {
        let s = self.snapshot;
        let usage = s.codex.as_ref().map(|c| &c.value);
        let profile = usage.and_then(|u| u.profile.as_ref());
        let mut out = String::from("Codex usage from ChatGPT");
        if let Some(name) = profile.and_then(|p| p.name.as_deref()) {
            out.push_str(" for ");
            write_safe(&mut out, name);
        }
        if let Some(at) = s.fetched_at() {
            write_local_clock(&mut out, ", updated ", at.as_millis());
        }
        out.push('\n');
        match s.status {
            Status::Fetching if usage.is_none() => out.push_str("Fetching usage from ChatGPT.\n"),
            Status::Failed(failure) => write_failure(&mut out, failure, Source::Chatgpt),
            Status::Ready | Status::Fetching | Status::Unavailable(_) => {}
        }
        let Some(usage) = usage else {
            return out;
        };
        if let Some(profile) = profile {
            self.write_codex_profile(&mut out, profile);
        }
        if s.codex_breakdown().is_some() {
            self.write_codex_shares(&mut out);
        }
        out.push_str("Plan          ");
        write_safe(&mut out, &usage.plan);
        out.push_str("\nCredits       ");
        match &usage.credits {
            None => out.push('-'),
            Some(c) if c.unlimited => out.push_str("unlimited"),
            Some(codex::Credits {
                balance: Some(balance), ..
            }) => write_safe(&mut out, balance),
            Some(c) => out.push_str(if c.has_credits { "yes" } else { "none" }),
        }
        let _ = writeln!(
            out,
            "\nSpend limit   {}",
            if usage.spend_limit_reached {
                "reached"
            } else {
                "not reached"
            }
        );
        if !usage.has_windows() {
            out.push_str("Limits        none on this plan\n");
            return out;
        }
        out.push_str("\nLimits\n");
        for limit in &usage.limits {
            for window in [&limit.primary, &limit.secondary].into_iter().flatten() {
                out.push_str("- ");
                write_safe(&mut out, &limit.name);
                let _ = write!(
                    out,
                    " ({}h window): {}% used",
                    window.window_seconds.div_euclid(3600),
                    whole(window.used_percent)
                );
                if let Some(at) = window.resets_at_ms {
                    write_local_clock(&mut out, ", resets ", at);
                }
                out.push('\n');
            }
        }
        out
    }

    fn write_codex_profile(&self, out: &mut String, p: &codex::Profile) {
        let s = self.snapshot;
        out.push_str("Tokens        ");
        let periods = [
            (s.codex_tokens(Period::Today), "today"),
            (s.codex_tokens(Period::Days7), "7d"),
            (s.codex_tokens(Period::Month), "month"),
            (p.lifetime_tokens, "lifetime"),
        ];
        for (i, (value, label)) in periods.into_iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write_count(out, value);
            let _ = write!(out, " {label}");
        }
        out.push_str("\nRecord        peak day ");
        write_count(out, p.peak_day_tokens);
        out.push_str(" tokens, longest chat ");
        match p.longest_turn_seconds {
            Some(sec) => {
                let _ = write!(out, "{}h {}m", sec / 3600, sec % 3600 / 60);
            }
            None => out.push('-'),
        }
        out.push_str(", streak ");
        write_count(out, p.streak_days);
        out.push_str(" days (best ");
        write_count(out, p.best_streak_days);
        out.push_str("), ");
        write_count(out, p.chats);
        out.push_str(" chats\nHabits        fast mode ");
        match p.fast_mode_percent {
            Some(pct) => {
                let _ = write!(out, "{}%", whole(pct));
            }
            None => out.push('-'),
        }
        out.push_str(", reasoning ");
        match &p.reasoning {
            Some(r) => write_safe(out, r),
            None => out.push('-'),
        }
        if let Some(pct) = p.reasoning_percent {
            let _ = write!(out, " ({}%)", whole(pct));
        }
        out.push('\n');
    }

    fn write_codex_shares(&self, out: &mut String) {
        let s = self.snapshot;
        for (what, shares) in [
            ("model", s.codex_model_shares(self.period)),
            ("surface", s.codex_surface_shares(self.period)),
        ] {
            let _ = write!(out, "Share by {what} ({}): ", self.period.label());
            if shares.is_empty() {
                out.push_str("none");
            }
            for (i, share) in shares.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_safe(out, &share.name);
                if !share.speed.is_empty() {
                    out.push(' ');
                    write_safe(out, &share.speed);
                }
                let _ = write!(out, " {}", codex::format_share(share.percent));
            }
            out.push('\n');
        }
    }

    fn grok_text(&self) -> String {
        let s = self.snapshot;
        let usage = s.grok.as_ref().map(|g| &g.value);
        let mut out = String::from("Grok usage from xAI");
        if let Some(at) = s.fetched_at() {
            write_local_clock(&mut out, ", updated ", at.as_millis());
        }
        out.push('\n');
        match s.status {
            Status::Fetching if usage.is_none() => out.push_str("Fetching usage from Grok.\n"),
            Status::Failed(failure) => write_failure(&mut out, failure, Source::Grok),
            Status::Ready | Status::Fetching | Status::Unavailable(_) => {}
        }
        let Some(u) = usage else {
            return out;
        };
        out.push_str("Plan          ");
        match u.plan() {
            Some(plan) => write_safe(&mut out, plan),
            None => out.push('-'),
        }
        out.push('\n');
        if let Some(url) = u.settings.as_ref().and_then(|st| st.usage_url.as_deref()) {
            out.push_str("Usage page    ");
            write_safe(&mut out, url);
            out.push_str(" (managed by your team)\n");
        }
        if !u.has_billing() {
            out.push_str("Billing       none reported for this plan\n");
            return out;
        }
        if let Some(used) = u.used_percent {
            let _ = write!(
                out,
                "Used          {:.0}% of the {} allowance",
                used.floor(),
                match u.period {
                    Some(grok::PeriodKind::Weekly) => "weekly",
                    Some(grok::PeriodKind::Monthly) => "monthly",
                    None => "plan's",
                }
            );
            if let Some(at) = u.resets_at_ms {
                let _ = write!(out, ", resets {}", local_date(at));
                write_local_clock(&mut out, " ", at);
            }
            out.push('\n');
        }
        for (i, product) in u.products.iter().enumerate() {
            out.push_str(if i == 0 { "By product    " } else { ", " });
            write_safe(&mut out, &product.name);
            let _ = write!(out, " {:.1}%", product.used_percent);
        }
        if !u.products.is_empty() {
            out.push('\n');
        }
        out.push_str("Credits       ");
        if u.prepaid_cents == Some(0) {
            out.push_str("none");
        } else {
            write_cents(&mut out, u.prepaid_cents);
        }
        out.push_str("\nPay as you go ");
        let turned_off = u
            .settings
            .as_ref()
            .and_then(|st| st.on_demand_enabled)
            .is_some_and(|on| !on);
        if turned_off || u.on_demand_cap_cents.unwrap_or(0) == 0 {
            out.push_str("off");
        } else {
            write_cents(&mut out, Some(u.on_demand_used_cents.unwrap_or(0)));
            out.push_str(" of ");
            write_cents(&mut out, u.on_demand_cap_cents);
            out.push_str(" this month");
        }
        out.push('\n');
        out
    }

    /// The JSON document, schema version 2.
    #[must_use]
    pub fn json(&self) -> String {
        let s = self.snapshot;
        let v = s.of(self.period);
        let (status, reason) = match s.status {
            Status::Ready => ("ready", None),
            Status::Fetching => ("fetching", None),
            Status::Failed(failure) => ("failed", Some(failure.tag())),
            Status::Unavailable(reason) => ("unavailable", Some(reason.tag())),
        };
        // A local record has spend only when its provider reported charges.
        let spend = s.scope != Some(Scope::Local) || v.totals.total_cost > 0.0;
        let doc = UsageDocument {
            kind: "usage",
            schema_version: 2,
            source: Source::of(s.scope).tag(),
            period: v.period.label(),
            status,
            reason,
            fetched_at_ms: s.fetched_at().map(UnixMillis::as_millis),
            budget: v.budget.map(|b| BudgetJson {
                limit: b.limit,
                spent: b.spent,
                period: b.period,
            }),
            recorded_since: (s.scope == Some(Scope::Local))
                .then(|| s.recorded_since(self.period).map(|day| day.to_string())),
            totals: totals_json(&v.totals, spend),
            models: v
                .models
                .iter()
                .map(|m| ModelJson {
                    model: &m.model,
                    totals: totals_json(&m.totals, spend),
                })
                .collect(),
            codex: s.codex.as_ref().map(|c| &c.value),
            grok: s.grok.as_ref().map(|g| &g.value),
            plan_limits: s.plan_limits.as_ref().map(|l| &l.value),
            plan_limits_failure: s.plan_failure.map(Failure::tag),
        };
        serde_json::to_string(&doc).unwrap_or_default()
    }
}

/// The plan limits a configured provider reported beside the local record:
/// one line per window, or why they could not be read.
fn write_plan_limits(out: &mut String, s: &Snapshot) {
    if let Some(limits) = &s.plan_limits {
        out.push_str("Plan limits");
        write_local_clock(out, ", updated ", limits.at_ms.as_millis());
        out.push('\n');
        for limit in &limits.value {
            for window in [&limit.primary, &limit.secondary].into_iter().flatten() {
                out.push_str("- ");
                write_safe(out, &limit.name);
                let _ = write!(out, ": {}% used", whole(window.used_percent));
                if limit.reached {
                    out.push_str(", limit reached");
                }
                if let Some(at) = window.resets_at_ms {
                    write_local_clock(out, ", resets ", at);
                }
                out.push('\n');
            }
        }
    }
    if let Some(failure) = s.plan_failure {
        out.push_str("Plan limits: ");
        write_failure(out, failure, Source::Plan);
    }
}

/// The JSON document, in the order its keys are written.
#[derive(Serialize)]
struct UsageDocument<'a> {
    kind: &'static str,
    schema_version: u32,
    source: &'static str,
    period: &'static str,
    status: &'static str,
    reason: Option<&'static str>,
    fetched_at_ms: Option<i64>,
    budget: Option<BudgetJson>,
    /// Absent unless the numbers are a local record; `null` when it holds everything.
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded_since: Option<Option<String>>,
    totals: TotalsJson,
    models: Vec<ModelJson<'a>>,
    codex: Option<&'a codex::Usage>,
    grok: Option<&'a grok::Usage>,
    plan_limits: Option<&'a Vec<codex::Limit>>,
    plan_limits_failure: Option<&'static str>,
}

#[derive(Serialize)]
struct BudgetJson {
    limit: f64,
    spent: f64,
    period: RefreshPeriod,
}

#[derive(Serialize)]
struct ModelJson<'a> {
    model: &'a str,
    totals: TotalsJson,
}

#[derive(Serialize)]
struct TotalsJson {
    total_tokens: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    reasoning_tokens: u64,
    request_count: u64,
    spend: Option<f64>,
}

fn totals_json(t: &Totals, spend: bool) -> TotalsJson {
    TotalsJson {
        total_tokens: t.total_tokens(),
        input_tokens: t.input_tokens,
        output_tokens: t.output_tokens,
        cache_read_tokens: t.cache_read_tokens,
        cache_write_tokens: t.cache_write_tokens,
        reasoning_tokens: t.reasoning_tokens,
        request_count: t.request_count,
        spend: spend.then_some(t.total_cost),
    }
}

const fn unavailable_text(reason: Unavailable) -> &'static str {
    match reason {
        Unavailable::NoGatewaySignIn => {
            "Usage needs an AI Gateway sign-in: run trogonai-agent login or set an API key."
        }
        Unavailable::NoTeam => "Usage needs a team: run trogonai-agent login and pick one.",
        Unavailable::UnsupportedProvider => "Usage isn't shown for this provider yet; it reads AI Gateway.",
        Unavailable::RefreshNeeded => {
            "The sign-in needs a refresh: send a message in trogonai, then run trogonai-agent usage again."
        }
    }
}

fn write_failure(out: &mut String, failure: Failure, source: Source) {
    let service = source.name();
    out.push_str("Refresh failed: ");
    let _ = match failure {
        Failure::Network => write!(out, "couldn't reach {service}"),
        Failure::Refused => write!(out, "{service} refused this sign-in"),
        Failure::NotAvailable if source == Source::AiGateway => {
            write!(out, "usage reports aren't available for this team")
        }
        Failure::NotAvailable => write!(out, "usage isn't available for this plan"),
        Failure::RateLimited => write!(out, "rate limited, try again shortly"),
        Failure::Server => write!(out, "{service} error"),
        Failure::BadResponse => write!(out, "unexpected {service} response"),
        Failure::Cache => write!(out, "couldn't save the usage cache"),
        Failure::Ledger => write!(out, "couldn't read {service}"),
    };
    out.push_str(".\n");
}

fn write_safe(out: &mut String, raw: &str) {
    out.push_str(&TerminalSafe::encode(raw.as_bytes(), usize::MAX).into_string());
}

fn write_count(out: &mut String, value: Option<u64>) {
    match value {
        Some(v) => {
            let _ = write!(out, "{v}");
        }
        None => out.push('-'),
    }
}

fn write_cents(out: &mut String, value: Option<i64>) {
    let Some(cents) = value else {
        out.push('-');
        return;
    };
    let cents = cents.max(0);
    let _ = write!(out, "${}.{:02}", cents / 100, cents % 100);
}

/// A percentage rounded half away from zero, as a person reads it.
fn whole(percent: f64) -> f64 {
    percent.round()
}

/// `<prefix>08:14 UTC`, in the local time zone, or `<prefix>unknown` outside
/// 1970 through 9999.
fn write_local_clock(out: &mut String, prefix: &str, ms: i64) {
    match LocalReading::at(ms) {
        Some(reading) => {
            let _ = write!(
                out,
                "{prefix}{:02}:{:02} {}",
                reading.hour(),
                reading.minute(),
                reading.zone()
            );
        }
        None => {
            let _ = write!(out, "{prefix}unknown");
        }
    }
}

/// `Oct 11, 2026` on the local calendar, or `Unknown` outside 1970 through 9999.
fn local_date(ms: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let Some(reading) = LocalReading::at(ms) else {
        return "Unknown".to_owned();
    };
    let date = reading.date();
    format!(
        "{} {}, {}",
        MONTHS[(date.month.saturating_sub(1) as usize).min(11)],
        date.day,
        date.year
    )
}

#[cfg(test)]
mod tests;
