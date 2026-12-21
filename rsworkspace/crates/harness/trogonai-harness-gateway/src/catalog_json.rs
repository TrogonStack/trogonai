//! Reading the model catalog off the wire.
//!
//! Every reader here is total: a field that is missing, of the wrong type, or
//! out of range answers the same as one that says no. That is deliberate. The
//! catalog gains fields faster than the runtime does, and a release that refused to list
//! any model because one entry grew a field the runtime did not recognise would take a
//! working install offline over an addition that concerned it not at all.
//!
//! The one thing that does reject the whole body is the absence of the `data`
//! array, because a response without it is not a short catalog, it is not a
//! catalog.

use serde_json::Value;
use trogonai_harness_types::{ModelId, ReasoningEffort};

use crate::model_catalog::{CatalogEntry, CatalogView, picker_catalog, sort_catalog};
use trogonai_harness_types::service_tier::PremiumLatencyCapability;

/// Why a catalog body could not be read.
///
/// Naming which one happened costs nothing and separates a gateway that answered with an error
/// page from one that answered with a catalog shaped wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MalformedCatalogError {
    /// The body is not JSON at all.
    #[error("the catalog body is not JSON")]
    NotJson,
    /// The body is JSON but not an object.
    #[error("the catalog body is not a JSON object")]
    NotAnObject,
    /// There is no `data` array to read entries from.
    #[error("the catalog body has no `data` array")]
    NoData,
}

/// The name this type had before it carried the `Error` suffix.
pub type MalformedCatalog = MalformedCatalogError;

/// Reads a catalog body into the entries `view` asks for.
///
/// The full view is every language model the gateway listed, in the order
/// [`sort_catalog`] puts them in. The picker view is that same list projected
/// down to the highlights, which is why the sort runs first either way: the
/// projection reads recency and names off an already-ordered list.
pub fn parse_catalog(body: &str, view: CatalogView) -> Result<Vec<CatalogEntry>, MalformedCatalogError> {
    let catalog = sorted_catalog(body)?;
    Ok(match view {
        CatalogView::Full => catalog,
        CatalogView::Picker => picker_catalog(&catalog),
    })
}

/// Reads every language model in a catalog body, in catalog order.
fn sorted_catalog(body: &str) -> Result<Vec<CatalogEntry>, MalformedCatalogError> {
    let parsed = serde_json::from_str::<Value>(body).map_err(|_| MalformedCatalogError::NotJson)?;
    let object = parsed.as_object().ok_or(MalformedCatalogError::NotAnObject)?;
    let data = object
        .get("data")
        .and_then(Value::as_array)
        .ok_or(MalformedCatalogError::NoData)?;

    let mut catalog: Vec<CatalogEntry> = data.iter().filter_map(catalog_entry).collect();
    sort_catalog(&mut catalog);
    Ok(catalog)
}

/// Reads one catalog entry, skipping anything that is not a language model.
///
/// An entry that names no type is kept. The gateway has always sent one, but a
/// catalog that stopped saying so would otherwise read as a catalog with no
/// models in it, and an empty picker is a worse answer than a picker that
/// offers something the runtime cannot send to.
fn catalog_entry(entry: &Value) -> Option<CatalogEntry> {
    let entry = entry.as_object()?;

    let model_type = match entry.get("type") {
        Some(Value::String(named)) if named.eq_ignore_ascii_case("language") => named.clone(),
        Some(Value::String(_)) => return None,
        _ => String::new(),
    };

    let id = ModelId::new(entry.get("id").and_then(Value::as_str)?).ok()?;

    let tags = entry.get("tags");
    let reasoning_efforts = reasoning_efforts(entry.get("reasoning_options"));

    Some(CatalogEntry {
        name: entry
            .get("name")
            .and_then(Value::as_str)
            .and_then(crate::model_catalog::ModelDisplayName::new),
        id,
        model_type,
        released: entry.get("released").and_then(Value::as_i64).unwrap_or_default(),
        has_tool_use: tagged(tags, "tool-use"),
        has_reasoning: tagged(tags, "reasoning") || !reasoning_efforts.is_empty(),
        reasoning_efforts,
        supports_fast_mode: supports_fast_mode(entry),
        premium_latency: premium_latency(entry),
        has_vision: tagged(tags, "vision"),
        has_file_input: tagged(tags, "file-input"),
        has_web_search: tagged(tags, "web-search"),
        has_explicit_caching: tagged(tags, "explicit-caching"),
        has_implicit_caching: tagged(tags, "implicit-caching"),
        context_window: positive_u32(entry.get("context_window")),
        max_tokens: positive_u32(entry.get("max_tokens")),
        web_search_price: web_search_price(entry.get("pricing")),
    })
}

/// The reasoning levels a model names, from the first option that lists any.
///
/// `auto` is dropped rather than listed, because it is what the runtime does when
/// nobody chooses, so offering it as a choice would offer the same behaviour
/// twice under two names.
fn reasoning_efforts(options: Option<&Value>) -> Vec<ReasoningEffort> {
    let Some(options) = options.and_then(Value::as_array) else {
        return Vec::new();
    };

    for option in options {
        let Some(option) = option.as_object() else {
            continue;
        };
        if option.get("type").and_then(Value::as_str) != Some("effort") {
            continue;
        }
        let Some(values) = option.get("values").and_then(Value::as_array) else {
            continue;
        };
        return values
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|raw| raw.parse::<ReasoningEffort>().ok())
            .filter(|effort| !effort.is_default())
            .take(ReasoningEffort::MAX_OPTIONS)
            .collect();
    }
    Vec::new()
}

/// Whether a model can be asked to answer faster for more money.
///
/// Three shapes say so: the option list the gateway publishes, a fast price
/// beside the ordinary one, and OpenAI's priority service tier, which is the
/// same product under the vendor's own name.
fn supports_fast_mode(entry: &serde_json::Map<String, Value>) -> bool {
    if has_toggle_option(entry.get("fast_options")) {
        return true;
    }

    let pricing = entry.get("pricing");
    if has_object_field(pricing, "fast") {
        return true;
    }

    let Some(owned_by) = entry.get("owned_by").and_then(Value::as_str) else {
        return false;
    };
    if !owned_by.eq_ignore_ascii_case("openai") {
        return false;
    }
    has_object_field(object_field(pricing, "service_tiers"), "priority")
}

fn premium_latency(
    entry: &serde_json::Map<String, Value>,
) -> trogonai_harness_types::service_tier::PremiumLatencyCapability {
    let pricing = entry.get("pricing");
    let tier = object_field(object_field(pricing, "service_tiers"), "ultrafast");
    let positive = |value: Option<&Value>| {
        let price = value.and_then(|value| value.as_f64().or_else(|| value.as_str()?.parse::<f64>().ok()));
        price.is_some_and(|price| price.is_finite() && price > 0.0)
    };
    let openai = entry
        .get("owned_by")
        .and_then(Value::as_str)
        .is_some_and(|owner| owner.eq_ignore_ascii_case("openai"));
    if openai
        && positive(object_field(tier, "input"))
        && positive(object_field(tier, "output"))
        && (object_field(pricing, "input_cache_read").is_none() || positive(object_field(tier, "input_cache_read")))
    {
        PremiumLatencyCapability::Ultrafast
    } else {
        PremiumLatencyCapability::Unsupported
    }
}

/// Whether an option list holds a toggle.
fn has_toggle_option(options: Option<&Value>) -> bool {
    let Some(options) = options.and_then(Value::as_array) else {
        return false;
    };
    options.iter().any(|option| {
        option
            .as_object()
            .and_then(|option| option.get("type"))
            .and_then(Value::as_str)
            == Some("toggle")
    })
}

/// One field of a value that may not be an object.
fn object_field<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value.and_then(Value::as_object).and_then(|map| map.get(key))
}

/// Whether a value holds an object under `key`.
fn has_object_field(value: Option<&Value>, key: &str) -> bool {
    object_field(value, key).is_some_and(Value::is_object)
}

/// A limit the catalog stated, or zero for one it did not.
fn positive_u32(value: Option<&Value>) -> u32 {
    match value.and_then(Value::as_i64) {
        Some(count) if count > 0 => u32::try_from(count).unwrap_or_default(),
        _ => 0,
    }
}

/// What a web search costs, however the catalog spelled the number.
///
/// The price is carried as text rather than parsed, because it is shown and
/// never arithmetic, and a currency figure that survives a round trip through
/// a float is not the figure the gateway published.
fn web_search_price(pricing: Option<&Value>) -> Option<String> {
    match object_field(pricing, "web_search")? {
        Value::String(price) => Some(price.clone()),
        price @ Value::Number(_) => Some(price.to_string()),
        _ => None,
    }
}

/// Whether a tag list names `needle`.
fn tagged(tags: Option<&Value>, needle: &str) -> bool {
    let Some(tags) = tags.and_then(Value::as_array) else {
        return false;
    };
    tags.iter()
        .filter_map(Value::as_str)
        .any(|tag| tag.eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests;
