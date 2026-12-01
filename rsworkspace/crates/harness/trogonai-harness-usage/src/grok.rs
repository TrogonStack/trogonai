//! A Grok plan's usage as the Grok CLI proxy (`cli-chat-proxy.grok.com/v1`)
//! reports it: how much of the plan's allowance this period has used, in
//! total and by product, and the bought credits and pay-as-you-go spending
//! beside it. Money is in US cents, as magnitudes: Grok stores bought
//! credits as negative cents. `/settings` adds the plan's name.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ParseError;
use crate::day::{self, UtcDay};
use crate::json::{self, Num};

mod constants;
pub use constants::{BILLING_PATH, MAX_BODY_BYTES, SETTINGS_PATH};
use constants::{MAX_CENTS, MAX_PERCENT, MAX_PRODUCTS, MAX_TEXT_BYTES, MAX_URL_BYTES};

/// How often the period that measures `used_percent` repeats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeriodKind {
    /// A week.
    Weekly,
    /// A calendar month.
    Monthly,
}

/// One product's share of the period's allowance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Product {
    /// Lowercase words, e.g. `grok build` from `PRODUCT_GROK_BUILD`.
    pub name: String,
    /// Percent of the period's allowance this product has used.
    pub used_percent: f64,
}

/// What `/settings` says about the plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// The plan's display name, e.g. `SuperGrok Heavy`.
    pub plan: Option<String>,
    /// Whether pay-as-you-go is on.
    pub on_demand_enabled: Option<bool>,
    /// Where a team manages its usage instead of the runtime showing it.
    pub usage_url: Option<String>,
}

/// A Grok plan's allowance, products and bought credits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Percent of the plan's allowance used this period.
    pub used_percent: Option<f64>,
    /// How often the period repeats.
    pub period: Option<PeriodKind>,
    /// When the period ends and the allowance resets.
    pub resets_at_ms: Option<i64>,
    /// Each product's share of the period's allowance.
    pub products: Vec<Product>,
    /// Bought credits left, in US cents.
    pub prepaid_cents: Option<i64>,
    /// Pay-as-you-go spending this month, in US cents.
    pub on_demand_used_cents: Option<i64>,
    /// The pay-as-you-go cap, in US cents.
    pub on_demand_cap_cents: Option<i64>,
    /// From `/settings`, when it answered.
    pub settings: Option<Settings>,
}

impl Usage {
    /// Whether billing reported anything to show.
    #[must_use]
    pub fn has_billing(&self) -> bool {
        self.used_percent.is_some()
            || !self.products.is_empty()
            || self.prepaid_cents.is_some()
            || self.on_demand_used_cents.is_some()
            || self.on_demand_cap_cents.is_some()
    }

    /// The plan's display name, from `/settings`.
    #[must_use]
    pub fn plan(&self) -> Option<&str> {
        self.settings.as_ref()?.plan.as_deref()
    }

    /// Whether every field is in range, for data read back from disk.
    #[must_use]
    pub fn valid(&self) -> bool {
        if self.used_percent.is_some_and(|v| !valid_percent(v)) {
            return false;
        }
        if self.products.len() > MAX_PRODUCTS {
            return false;
        }
        if self
            .products
            .iter()
            .any(|p| !json::text_within(&p.name, MAX_TEXT_BYTES) || !valid_percent(p.used_percent))
        {
            return false;
        }
        if [self.prepaid_cents, self.on_demand_used_cents, self.on_demand_cap_cents]
            .into_iter()
            .flatten()
            .any(|c| !(0..=MAX_CENTS).contains(&c))
        {
            return false;
        }
        if let Some(settings) = &self.settings {
            if settings
                .plan
                .as_deref()
                .is_some_and(|p| !json::text_within(p, MAX_TEXT_BYTES))
            {
                return false;
            }
            if settings.usage_url.as_deref().is_some_and(|u| !valid_url(u)) {
                return false;
            }
        }
        true
    }
}

fn valid_percent(v: f64) -> bool {
    v.is_finite() && (0.0..=MAX_PERCENT).contains(&v)
}

fn valid_url(url: &str) -> bool {
    url.len() <= MAX_URL_BYTES && url.starts_with("https://")
}

/// Parses a `/billing?format=credits` body: the credits shape, or the older
/// monthly shape it replaced. A plan without billing data parses to the
/// default, empty `Usage`.
///
/// # Errors
///
/// [`ParseError`] for anything that is not a well-formed response.
pub fn parse_billing(body: &[u8]) -> Result<Usage, ParseError> {
    let root = json::parse_object(body, MAX_BODY_BYTES)?;
    let mut usage = Usage {
        used_percent: None,
        period: None,
        resets_at_ms: None,
        products: Vec::new(),
        prepaid_cents: None,
        on_demand_used_cents: None,
        on_demand_cap_cents: None,
        settings: None,
    };
    let config = match json::present(&root, "config") {
        None => return Ok(usage),
        Some(Value::Object(config)) => config,
        Some(_) => return Err(ParseError),
    };

    usage.used_percent = percent(config.get("creditUsagePercent"))?;
    if let Some(value) = json::present(config, "currentPeriod") {
        let Value::Object(period) = value else {
            return Err(ParseError);
        };
        if let Some(Value::String(kind)) = period.get("type") {
            if kind.ends_with("_WEEKLY") {
                usage.period = Some(PeriodKind::Weekly);
            }
            if kind.ends_with("_MONTHLY") {
                usage.period = Some(PeriodKind::Monthly);
            }
        }
        if let Some(Value::String(end)) = period.get("end") {
            usage.resets_at_ms = time_of(end);
        }
    }

    // The older shape: a monthly allowance and what was used of it.
    if usage.used_percent.is_none() {
        let limit = cents(config.get("monthlyLimit"))?;
        let used = cents(config.get("used"))?;
        if let Some(limit) = limit.filter(|l| *l > 0) {
            let share = used.unwrap_or(0) as f64 * 100.0 / limit as f64;
            usage.used_percent = Some(share.min(MAX_PERCENT));
            if usage.period.is_none() {
                usage.period = Some(PeriodKind::Monthly);
            }
        }
    }
    if usage.resets_at_ms.is_none()
        && let Some(Value::String(end)) = config.get("billingPeriodEnd")
    {
        usage.resets_at_ms = time_of(end);
    }
    // proto3 leaves out a zero, so a period without a percentage is unused.
    if usage.used_percent.is_none() && usage.period.is_some() {
        usage.used_percent = Some(0.0);
    }

    if let Some(value) = json::present(config, "productUsage") {
        let Value::Array(items) = value else {
            return Err(ParseError);
        };
        let mut products = Vec::new();
        for item in items {
            let Value::Object(item) = item else {
                return Err(ParseError);
            };
            if products.len() == MAX_PRODUCTS {
                break;
            }
            let Some(product) = item.get("product") else {
                continue;
            };
            let Value::String(product) = product else {
                return Err(ParseError);
            };
            let Some(name) = product_name(product) else {
                continue;
            };
            // proto3 leaves out a zero.
            let used = percent(item.get("usagePercent"))?.unwrap_or(0.0);
            products.push(Product {
                name,
                used_percent: used,
            });
        }
        usage.products = products;
    }

    usage.prepaid_cents = cents(config.get("prepaidBalance"))?;
    usage.on_demand_used_cents = cents(config.get("onDemandUsed"))?;
    usage.on_demand_cap_cents = cents(config.get("onDemandCap"))?;
    if !usage.valid() {
        return Err(ParseError);
    }
    Ok(usage)
}

/// Parses `/settings`, keeping only the plan's name, pay-as-you-go and a
/// team's usage page.
///
/// # Errors
///
/// [`ParseError`] for anything that is not a well-formed response.
pub fn parse_settings(body: &[u8]) -> Result<Settings, ParseError> {
    let root = json::parse_object(body, MAX_BODY_BYTES)?;
    let plan = match short_text(root.get("subscription_tier_display"))? {
        Some(plan) => Some(plan),
        None => short_text(root.get("subscription_tier"))?,
    };
    let on_demand_enabled = match root.get("on_demand_enabled") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(enabled)) => Some(*enabled),
        Some(_) => return Err(ParseError),
    };
    let usage_url = match root.get("usage_billing_redirect_url") {
        Some(Value::String(url)) if valid_url(url) => Some(url.clone()),
        _ => None,
    };
    Ok(Settings {
        plan,
        on_demand_enabled,
        usage_url,
    })
}

/// `PRODUCT_GROK_BUILD` as `grok build`; `None` for an unnamed product.
fn product_name(raw: &str) -> Option<String> {
    let bare = raw.strip_prefix("PRODUCT_").unwrap_or(raw);
    if bare.is_empty() || bare.len() > MAX_TEXT_BYTES || bare == "UNSPECIFIED" {
        return None;
    }
    Some(
        bare.chars()
            .map(|c| if c == '_' { ' ' } else { c.to_ascii_lowercase() })
            .collect(),
    )
}

/// A percentage, or `None` when absent.
fn percent(value: Option<&Value>) -> Result<Option<f64>, ParseError> {
    let f = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => match json::num(v).ok_or(ParseError)? {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        },
    };
    if !valid_percent(f) {
        return Err(ParseError);
    }
    Ok(Some(f))
}

/// A `Cent` (`{"val": n}`) as a magnitude in US cents, or `None` when absent.
/// proto3 sends a zero as `{}` and may send an int64 as a string.
fn cents(value: Option<&Value>) -> Result<Option<i64>, ParseError> {
    let object = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(o)) => o,
        Some(_) => return Err(ParseError),
    };
    let n = match object.get("val") {
        None | Some(Value::Null) => 0,
        Some(Value::String(s)) => s.parse::<i64>().map_err(|_| ParseError)?,
        Some(v) => match json::num(v).ok_or(ParseError)? {
            Num::Int(i) => i,
            Num::Float(f) if f.is_finite() && f.abs() <= MAX_CENTS as f64 => f as i64,
            Num::Float(_) => return Err(ParseError),
        },
    };
    if !(-MAX_CENTS..=MAX_CENTS).contains(&n) {
        return Err(ParseError);
    }
    Ok(Some(n.abs()))
}

fn short_text(value: Option<&Value>) -> Result<Option<String>, ParseError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(json::text_within(s, MAX_TEXT_BYTES).then(|| s.clone())),
        Some(_) => Err(ParseError),
    }
}

/// An RFC 3339 time (`2026-06-08T00:00:00Z`, with an optional fraction and
/// offset) in milliseconds since the Unix epoch, or `None` when malformed.
pub(crate) fn time_of(text: &str) -> Option<i64> {
    let t = text.as_bytes();
    if t.len() < 20
        || t[4] != b'-'
        || t[7] != b'-'
        || (t[10] != b'T' && t[10] != b't')
        || t[13] != b':'
        || t[16] != b':'
    {
        return None;
    }
    let year = day::digits(&t[0..4])?;
    let month = day::digits(&t[5..7])?;
    let day_of_month = day::digits(&t[8..10])?;
    let hour = day::digits(&t[11..13])?;
    let minute = day::digits(&t[14..16])?;
    let second = day::digits(&t[17..19])?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day_of_month) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    let mut i = 19;
    let mut millis: i64 = 0;
    if t.get(i) == Some(&b'.') {
        i += 1;
        let mut places = 0;
        while i < t.len() && t[i].is_ascii_digit() {
            if places < 3 {
                millis = millis * 10 + i64::from(t[i] - b'0');
                places += 1;
            }
            i += 1;
        }
        if places == 0 {
            return None;
        }
        while places < 3 {
            millis *= 10;
            places += 1;
        }
    }

    if i >= t.len() {
        return None;
    }
    let mut offset_minutes: i64 = 0;
    match t[i] {
        b'Z' | b'z' => {
            if i + 1 != t.len() {
                return None;
            }
        }
        b'+' | b'-' => {
            if t.len() != i + 6 || t[i + 3] != b':' {
                return None;
            }
            let offset_hours = day::digits(&t[i + 1..i + 3])?;
            let offset_min = day::digits(&t[i + 4..i + 6])?;
            offset_minutes = offset_hours * 60 + offset_min;
            if t[i] == b'-' {
                offset_minutes = -offset_minutes;
            }
        }
        _ => return None,
    }

    let seconds = UtcDay::civil(year, month, day_of_month).days() * 86_400 + hour * 3600 + minute * 60 + second
        - offset_minutes * 60;
    Some(seconds * 1000 + millis)
}

#[cfg(test)]
mod tests;
