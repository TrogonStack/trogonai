use serde_json::{Map, Number, Value};

use crate::ParseError;

pub(crate) type Object = Map<String, Value>;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Num {
    Int(i64),
    Float(f64),
}

pub(crate) fn num(value: &Value) -> Option<Num> {
    let Value::Number(n) = value else {
        return None;
    };
    of_number(n)
}

fn of_number(n: &Number) -> Option<Num> {
    let literal = n.to_string();
    if literal.contains(['.', 'e', 'E']) {
        return n.as_f64().map(Num::Float);
    }
    n.as_i64().map(Num::Int)
}

pub(crate) fn parse_object(body: &[u8], limit: usize) -> Result<Object, ParseError> {
    if body.len() > limit {
        return Err(ParseError);
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(object)) => Ok(object),
        _ => Err(ParseError),
    }
}

pub(crate) fn present<'a>(object: &'a Object, key: &str) -> Option<&'a Value> {
    object.get(key).filter(|value| !value.is_null())
}

pub(crate) fn finite_at_least_zero(value: &Value) -> Result<f64, ParseError> {
    let f = match num(value).ok_or(ParseError)? {
        Num::Int(i) => i as f64,
        Num::Float(f) => f,
    };
    if !f.is_finite() || f < 0.0 {
        return Err(ParseError);
    }
    Ok(f)
}

pub(crate) fn text_within(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max
}
