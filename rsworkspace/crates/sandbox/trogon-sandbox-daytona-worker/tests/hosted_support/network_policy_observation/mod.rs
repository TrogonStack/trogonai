//! Reads the network policy fields of an owned Daytona sandbox into shapes that carry no values, so a hosted report
//! can say whether the policy reached the provider without echoing it.

use serde_json::Value;

/// Most bytes of a sandbox record the observer reads.
pub const MAX_BODY_BYTES: usize = 64 * 1024;

/// The shape of one JSON field, with its value dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Missing,
    Null,
    BooleanTrue,
    BooleanFalse,
    StringEmpty,
    StringNonempty,
    ArrayEmpty,
    ArrayStrings,
    ArrayMixed,
    Number,
    Object,
}

impl Field {
    pub fn of(value: Option<&Value>) -> Self {
        match value {
            None => Self::Missing,
            Some(Value::Null) => Self::Null,
            Some(Value::Bool(true)) => Self::BooleanTrue,
            Some(Value::Bool(false)) => Self::BooleanFalse,
            Some(Value::String(text)) if text.is_empty() => Self::StringEmpty,
            Some(Value::String(_)) => Self::StringNonempty,
            Some(Value::Array(items)) if items.is_empty() => Self::ArrayEmpty,
            Some(Value::Array(items)) if items.iter().all(Value::is_string) => Self::ArrayStrings,
            Some(Value::Array(_)) => Self::ArrayMixed,
            Some(Value::Number(_)) => Self::Number,
            Some(Value::Object(_)) => Self::Object,
        }
    }
}

/// What a lookup of one owned sandbox found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observation {
    Open,
    OwnedNativePresent {
        block_all: Field,
        allow_cidrs: Field,
        allow_domains: Field,
    },
    ReconciliationRequired,
    RequestFailed,
    NativeAbsent,
    UnexpectedHttpStatus,
    BodyTooLarge,
    JsonMalformed,
    IdentityMismatch,
    LeaseLabelMismatch,
}

/// The identity a record must carry to count as owned by the lease under test.
pub struct Owner<'a> {
    pub sandbox_id: &'a str,
    pub lease_id: &'a str,
}

fn read(status: u16, body: &[u8]) -> Result<Value, Observation> {
    match status {
        200 => {}
        404 => return Err(Observation::NativeAbsent),
        _ => return Err(Observation::UnexpectedHttpStatus),
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(Observation::BodyTooLarge);
    }
    serde_json::from_slice(body).map_err(|_| Observation::JsonMalformed)
}

/// The harness verifies the organization of the project key before it runs the lane.
pub fn verify_owned(status: u16, body: &[u8], owner: &Owner<'_>) -> Result<(), Observation> {
    let record = read(status, body)?;
    if record.get("id").and_then(Value::as_str) != Some(owner.sandbox_id) {
        return Err(Observation::IdentityMismatch);
    }
    if record.pointer("/labels/trogon.lease_id").and_then(Value::as_str) != Some(owner.lease_id) {
        return Err(Observation::LeaseLabelMismatch);
    }
    Ok(())
}

pub fn parse_policy(status: u16, body: &[u8]) -> Observation {
    let policy = match read(status, body) {
        Ok(policy) => policy,
        Err(error) => return error,
    };
    let Some(revision) = policy.get("desired_revision").and_then(Value::as_i64) else {
        return Observation::ReconciliationRequired;
    };
    let Some(applied) = policy.get("applied") else {
        return Observation::ReconciliationRequired;
    };
    if !policy["error"].is_null() || (!applied.is_null() && policy["applied_revision"].as_i64() != Some(revision)) {
        return Observation::ReconciliationRequired;
    }
    if applied.is_null() {
        return if policy["desired"].is_null() {
            Observation::Open
        } else {
            Observation::ReconciliationRequired
        };
    }
    Observation::OwnedNativePresent {
        block_all: Field::of(applied.get("block_all")),
        allow_cidrs: Field::of(applied.get("allow_cidrs")),
        allow_domains: Field::of(applied.get("allow_domains")),
    }
}

/// What a run of the egress check observed about the two leases it created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub allow_all_control: Observation,
    pub deny_all_restricted: Observation,
    pub unexpected_grant_count: usize,
}

impl Report {
    /// Whether both leases were seen, the control unrestricted, the restricted lease blocked, and no other lease
    /// appeared.
    pub fn complete(&self) -> bool {
        let control = matches!(
            self.allow_all_control,
            Observation::Open
                | Observation::OwnedNativePresent {
                    block_all: Field::BooleanFalse,
                    ..
                }
        );
        let restricted = matches!(
            self.deny_all_restricted,
            Observation::OwnedNativePresent {
                block_all: Field::BooleanTrue,
                allow_cidrs: Field::ArrayEmpty,
                allow_domains: Field::Missing | Field::Null | Field::ArrayEmpty,
            }
        );
        control && restricted && self.unexpected_grant_count == 0
    }
}

#[cfg(test)]
mod tests;
