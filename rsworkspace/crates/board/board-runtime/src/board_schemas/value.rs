use std::{net::Ipv6Addr, sync::LazyLock};

use board_domain::schema_registry::equivalent;
use serde::Serialize;
use serde_json::{Map, Value};

use super::{COMMIT_SHA_PATTERN, DEPLOYMENT_URL_PATTERN};

pub(super) fn valid(schema: &Value, value: &Value) -> bool {
    let Value::Object(schema) = schema else {
        return schema.as_bool() == Some(true);
    };
    if !schema.get("type").is_none_or(|types| {
        if let Some(types) = types.as_array() {
            types.iter().any(|expected| has_type(value, expected))
        } else {
            has_type(value, types)
        }
    }) || !schema.get("const").is_none_or(|constant| equivalent(value, constant))
        || !schema
            .get("enum")
            .and_then(Value::as_array)
            .is_none_or(|variants| variants.iter().any(|variant| equivalent(value, variant)))
    {
        return false;
    }

    let shape_matches = match value {
        Value::String(text) => string_matches(schema, value, text),
        Value::Number(number) => number.as_f64().is_some_and(|number| number_matches(schema, number)),
        Value::Array(items) => {
            within_limits(schema, "minItems", "maxItems", items.len())
                && schema
                    .get("items")
                    .is_none_or(|item| items.iter().all(|value| valid(item, value)))
        }
        Value::Object(fields) => object_matches(schema, fields),
        _ => true,
    };
    shape_matches
        && schema
            .get("allOf")
            .and_then(Value::as_array)
            .is_none_or(|rules| rules.iter().all(|rule| valid(rule, value)))
        && schema
            .get("anyOf")
            .and_then(Value::as_array)
            .is_none_or(|rules| rules.iter().any(|rule| valid(rule, value)))
        && schema
            .get("oneOf")
            .and_then(Value::as_array)
            .is_none_or(|rules| rules.iter().filter(|rule| valid(rule, value)).take(2).count() == 1)
        && schema.get("not").is_none_or(|rule| !valid(rule, value))
}

fn has_type(value: &Value, expected: &Value) -> bool {
    match expected.as_str() {
        Some("object") => value.is_object(),
        Some("array") => value.is_array(),
        Some("string") => value.is_string(),
        Some("number") => value.is_number(),
        Some("integer") => value.as_f64().is_some_and(|number| number.fract() == 0.0),
        Some("boolean") => value.is_boolean(),
        Some("null") => value.is_null(),
        _ => false,
    }
}

fn within_limits(schema: &Map<String, Value>, min: &str, max: &str, count: usize) -> bool {
    number(schema, min).is_none_or(|min| count as f64 >= min)
        && number(schema, max).is_none_or(|max| count as f64 <= max)
}

fn number(schema: &Map<String, Value>, keyword: &str) -> Option<f64> {
    schema.get(keyword).and_then(Value::as_f64)
}

fn number_matches(schema: &Map<String, Value>, value: f64) -> bool {
    number(schema, "minimum").is_none_or(|min| value >= min)
        && number(schema, "maximum").is_none_or(|max| value <= max)
        && number(schema, "exclusiveMinimum").is_none_or(|min| value > min)
        && number(schema, "exclusiveMaximum").is_none_or(|max| value < max)
        && number(schema, "multipleOf").is_none_or(|divisor| (value / divisor).fract() == 0.0)
}

fn object_matches(schema: &Map<String, Value>, fields: &Map<String, Value>) -> bool {
    if schema
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|required| {
            required
                .iter()
                .filter_map(Value::as_str)
                .any(|name| !fields.contains_key(name))
        })
    {
        return false;
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    fields.iter().all(|(name, child)| {
        properties
            .and_then(|properties| properties.get(name))
            .or_else(|| schema.get("additionalProperties"))
            .is_none_or(|rule| valid(rule, child))
    })
}

fn string_matches(schema: &Map<String, Value>, value: &Value, text: &str) -> bool {
    within_limits(schema, "minLength", "maxLength", text.chars().count())
        && schema.get("format").and_then(Value::as_str).is_none_or(|format| format_matches(format, value, text))
        // Only the two trusted built-in definitions use patterns.
        && schema.get("pattern").and_then(Value::as_str).is_none_or(|pattern| match pattern {
            COMMIT_SHA_PATTERN => matches!(text.len(), 40 | 64)
                && text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
            DEPLOYMENT_URL_PATTERN => text.starts_with("https://"),
            _ => false,
        })
}

fn format_matches(format: &str, value: &Value, text: &str) -> bool {
    match format {
        "date" => date(text),
        "time" => time(text),
        "date-time" => text
            .split_once(|c: char| matches!(c, 'T' | 't') || c.is_whitespace())
            .is_some_and(|(day, clock)| date(day) && time(clock)),
        "email" => email(text),
        "uri" => URI.as_ref().is_some_and(|validator| validator.is_valid(value)),
        "uuid" => uuid(text),
        "hostname" => hostname(text),
        "ipv4" => ipv4(text),
        "ipv6" => text.parse::<Ipv6Addr>().is_ok(),
        _ => false,
    }
}

#[derive(Serialize)]
struct UriSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    format: &'static str,
}

static URI: LazyLock<Option<jsonschema::Validator>> = LazyLock::new(|| {
    jsonschema::options()
        .should_validate_formats(true)
        .build(
            &serde_json::to_value(UriSchema {
                kind: "string",
                format: "uri",
            })
            .ok()?,
        )
        .ok()
});

fn date(text: &str) -> bool {
    let mut parts = text.split('-');
    let (Some(year), Some(month), Some(day), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if year.len() != 4
        || month.len() != 2
        || day.len() != 2
        || ![year, month, day]
            .into_iter()
            .all(|part| part.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) = (year.parse(), month.parse(), day.parse()) else {
        return false;
    };
    chrono::NaiveDate::from_ymd_opt(year, month, day).is_some()
}

fn time(text: &str) -> bool {
    let [h1, h2, b':', m1, m2, b':', s1, s2, suffix @ ..] = text.as_bytes() else {
        return false;
    };
    let (Some(hour), Some(minute), Some(second)) = (pair(*h1, *h2), pair(*m1, *m2), pair(*s1, *s2)) else {
        return false;
    };
    if hour > 23 || minute > 59 || second > 60 || (second == 60 && (hour != 23 || minute != 59)) {
        return false;
    }
    let zone = if let [b'.', rest @ ..] = suffix {
        let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        if digits == 0 {
            return false;
        }
        &rest[digits..]
    } else {
        suffix
    };
    match zone {
        [] | [b'z' | b'Z'] => true,
        [b'+' | b'-', a, b] => pair(*a, *b).is_some(),
        [b'+' | b'-', a, b, c, d] | [b'+' | b'-', a, b, b':', c, d] => pair(*a, *b).is_some() && pair(*c, *d).is_some(),
        _ => false,
    }
}

fn pair(left: u8, right: u8) -> Option<u8> {
    (left.is_ascii_digit() && right.is_ascii_digit()).then(|| (left - b'0') * 10 + (right - b'0'))
}

fn domain_label(label: &str) -> bool {
    label.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && label.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
        && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn email(text: &str) -> bool {
    text.split_once('@').is_some_and(|(local, domain)| {
        let atom = |part: &str| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+/=?^_\x60{|}~-".contains(&byte))
        };
        local.split('.').all(atom) && domain.contains('.') && domain.split('.').all(domain_label)
    })
}

fn hostname(text: &str) -> bool {
    let base = text.strip_suffix('.').unwrap_or(text);
    base.len() <= 253 && base.split('.').all(|label| label.len() <= 63 && domain_label(label))
}

fn ipv4(text: &str) -> bool {
    let mut segments = 0;
    text.split('.').all(|part| {
        segments += 1;
        part.len() <= 3 && part.bytes().all(|byte| byte.is_ascii_digit()) && part.parse::<u8>().is_ok()
    }) && segments == 4
}

fn uuid(text: &str) -> bool {
    let plain = if text
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("urn:uuid:"))
    {
        &text[9..]
    } else {
        text
    };
    plain.len() == 36
        && plain.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}
