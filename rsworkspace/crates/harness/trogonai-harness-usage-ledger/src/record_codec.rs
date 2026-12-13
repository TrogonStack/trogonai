//! How a generation the runtime has already paid for is written down and read back.
//!
//! The stored shape names totals where [`GenerationRecord`] keeps parts:
//! `input_tokens` is the prompt with its cache counts already folded in, and
//! `output_tokens` is the completion with its reasoning already folded in.
//! Reading subtracts them back out, which is what makes a stored record whose
//! parts do not fit inside their own totals impossible to load rather than
//! merely wrong.

use std::fmt::Write as _;

use serde_json::{Map, Value};
use trogonai_harness_types::{
    GatewayTimestamp, GenerationCost, GenerationId, GenerationRecord, GenerationTokens, ModelId,
};

use crate::WRITE_CANNOT_FAIL;
use crate::event::is_reportable_model;

/// What was stored is not an account of a generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("what was stored is not an account of a generation")]
pub(crate) struct MalformedRecordError;

/// Appends one record in the shape the profile ledger stores it in.
pub(crate) fn write(out: &mut String, record: &GenerationRecord) {
    out.push_str("{\"id\":");
    push_json_string(out, record.id.as_str());
    write!(out, ",\"created_at_ms\":{},\"model\":", record.created_at.as_millis()).expect(WRITE_CANNOT_FAIL);
    push_json_string(out, record.model.as_str());
    write!(
        out,
        ",\"input_tokens\":{},\"output_tokens\":{},\"cache_read_tokens\":{},\"cache_write_tokens\":{},\"reasoning_tokens\":",
        record.tokens.input(),
        record.tokens.output(),
        record.tokens.cache_read(),
        record.tokens.cache_write(),
    )
    .expect(WRITE_CANNOT_FAIL);
    match record.tokens.reasoning() {
        Some(reasoning) => write!(out, "{reasoning}").expect(WRITE_CANNOT_FAIL),
        None => out.push_str("null"),
    }
    write!(
        out,
        ",\"billable_web_search_calls\":{},\"total_cost\":{}}}",
        record.billable_web_search_calls,
        record.cost.amount(),
    )
    .expect(WRITE_CANNOT_FAIL);
}

/// Reads back one record the runtime stored earlier.
///
/// Everything is checked again on the way in. The file is on a disk the runtime does not
/// own, and a record loaded from it is billed against and reported on.
///
/// # Errors
///
/// Answers [`MalformedRecordError`] when the object is not the stored shape, when a
/// count is not a count, or when the parts do not fit inside the totals that
/// were written down for them.
pub(crate) fn parse(value: &Value) -> Result<GenerationRecord, MalformedRecordError> {
    let Value::Object(fields) = value else {
        return Err(MalformedRecordError);
    };
    if fields.len() != 9 && fields.len() != 10 {
        return Err(MalformedRecordError);
    }

    let id = GenerationId::parse(string_field(fields, "id")?).map_err(|_| MalformedRecordError)?;
    let model = ModelId::new(string_field(fields, "model")?).map_err(|_| MalformedRecordError)?;
    if !is_reportable_model(&model) {
        return Err(MalformedRecordError);
    }

    let created_at = i64::try_from(count(fields, "created_at_ms")?).map_err(|_| MalformedRecordError)?;

    let input = count(fields, "input_tokens")?;
    let output = count(fields, "output_tokens")?;
    let cache_read = count(fields, "cache_read_tokens")?;
    let cache_write = count(fields, "cache_write_tokens")?;
    let reasoning = match fields.get("reasoning_tokens").ok_or(MalformedRecordError)? {
        Value::Null => None,
        _ => Some(count(fields, "reasoning_tokens")?),
    };

    let tokens = tokens_from_totals(input, output, cache_read, cache_write, reasoning).ok_or(MalformedRecordError)?;

    Ok(GenerationRecord {
        id,
        created_at: GatewayTimestamp::from_millis(created_at),
        model,
        cost: GenerationCost::new(number(fields, "total_cost")?).ok_or(MalformedRecordError)?,
        tokens,
        billable_web_search_calls: match fields.get("billable_web_search_calls") {
            Some(_) => count(fields, "billable_web_search_calls")?,
            None => 0,
        },
    })
}

/// Token parts from the totals they are stored as: the input with both cache counts folded in,
/// and the output with the reasoning folded in. `None` when the parts do not fit the totals.
pub(crate) fn tokens_from_totals(
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    reasoning: Option<u64>,
) -> Option<GenerationTokens> {
    let prompt = input.checked_sub(cache_read)?.checked_sub(cache_write)?;
    let completion = output.checked_sub(reasoning.unwrap_or(0))?;
    GenerationTokens::new(prompt, completion, cache_read, cache_write, reasoning)
}

/// Writes a JSON string, escaping whatever the text happens to hold.
pub(crate) fn push_json_string(out: &mut String, value: &str) {
    let quoted = serde_json::to_string(value).expect("a string is always representable as JSON");
    out.push_str(&quoted);
}

fn string_field<'a>(fields: &'a Map<String, Value>, key: &str) -> Result<&'a str, MalformedRecordError> {
    fields.get(key).and_then(Value::as_str).ok_or(MalformedRecordError)
}

fn count(fields: &Map<String, Value>, key: &str) -> Result<u64, MalformedRecordError> {
    fields.get(key).and_then(Value::as_u64).ok_or(MalformedRecordError)
}

fn number(fields: &Map<String, Value>, key: &str) -> Result<f64, MalformedRecordError> {
    fields.get(key).and_then(Value::as_f64).ok_or(MalformedRecordError)
}

#[cfg(test)]
mod tests;
