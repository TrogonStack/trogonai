//! Which provider and credential a cut-off turn was routed through.

use crate::constants::HOST_BOUND_SOURCE;
use serde_json::{Map, Value};
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::provider::parse_saved;
use trogonai_harness_types::{ContentHash, CredentialAuthority, ModelId, ProviderId};

use crate::durable::{DurableBytes, exact_object};
use crate::stored_session::SessionFormatError;

/// Which provider and credential a cut-off turn was using.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnAuthority {
    /// The provider the turn was sent through.
    pub provider: ProviderId,
    /// The model it was sent to.
    pub model: ModelId,
    /// Which credential source answered, when one did.
    pub credential_source: Option<CredentialSource>,
    /// The authority that credential spoke with, when one did.
    pub credential_identity: Option<CredentialAuthority>,
}

impl TurnAuthority {
    /// A route with no credential recorded.
    #[must_use]
    pub fn new(provider: ProviderId, model: ModelId) -> Self {
        Self {
            provider,
            model,
            credential_source: None,
            credential_identity: None,
        }
    }
}

/// How a cut-off turn's route is written down.
#[must_use]
pub fn turn_authority_json(authority: &TurnAuthority) -> Value {
    let mut record = Map::new();
    record.insert(
        "provider".to_owned(),
        serde_json::to_value(authority.provider).expect("a provider name encodes"),
    );
    record.insert(
        "model".to_owned(),
        DurableBytes::from(authority.model.as_str()).to_json(),
    );
    record.insert(
        "credential_source".to_owned(),
        authority
            .credential_source
            .map(|source| Value::String(source.label().to_owned()))
            .unwrap_or(Value::Null),
    );
    record.insert(
        "credential_identity".to_owned(),
        authority
            .credential_identity
            .map(|identity| Value::String(identity.digest().to_string()))
            .unwrap_or(Value::Null),
    );
    Value::Object(record)
}

/// Reads a cut-off turn's route back.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the object is not exactly the
/// four fields this runtime writes, when a provider or credential source is not one
/// The runtime knows, when an identity is present without a source, or when an identity
/// is not thirty-two lowercase hex digits.
pub fn parse_turn_authority(value: &Value) -> Result<TurnAuthority, SessionFormatError> {
    parse_turn_authority_inner(value, false)
}

pub(crate) fn parse_extended_turn_authority(value: &Value) -> Result<TurnAuthority, SessionFormatError> {
    parse_turn_authority_inner(value, true)
}

fn parse_turn_authority_inner(value: &Value, configured_witness: bool) -> Result<TurnAuthority, SessionFormatError> {
    let object = exact_object(
        value,
        &["provider", "model", "credential_source", "credential_identity"],
    )?;
    let provider = parse_saved(object.get("provider").ok_or(SessionFormatError::Malformed)?)
        .map_err(|_| SessionFormatError::Malformed)?;
    let model_bytes = DurableBytes::required_from_object(object, "model")?;
    let model = ModelId::new(model_bytes.as_str().ok_or(SessionFormatError::Malformed)?)
        .map_err(|_| SessionFormatError::Malformed)?;
    let credential_source = match object.get("credential_source") {
        Some(Value::Null) => None,
        Some(Value::String(text)) if configured_witness && text == "configured" => Some(CredentialSource::Configured),
        Some(Value::String(text)) => Some(
            text.parse::<CredentialSource>()
                .map_err(|_| SessionFormatError::Malformed)?,
        ),
        _ => return Err(SessionFormatError::Malformed),
    };
    let credential_identity = match object.get("credential_identity") {
        Some(Value::Null) => None,
        Some(Value::String(hex)) => Some(parse_credential_identity(hex)?),
        _ => return Err(SessionFormatError::Malformed),
    };
    if credential_source == Some(CredentialSource::Configured)
        && (!matches!(provider, ProviderId::Configured(identity) if identity.is_bound())
            || credential_identity.is_none())
    {
        return Err(SessionFormatError::Malformed);
    }
    if credential_identity.is_some() && credential_source.is_none() {
        return Err(SessionFormatError::Malformed);
    }
    Ok(TurnAuthority {
        provider,
        model,
        credential_source,
        credential_identity,
    })
}

fn parse_credential_identity(hex: &str) -> Result<CredentialAuthority, SessionFormatError> {
    let digest = ContentHash::parse(hex).ok_or(SessionFormatError::Malformed)?;
    serde_json::from_value(serde_json::to_value(digest).map_err(|_| SessionFormatError::Malformed)?)
        .map_err(|_| SessionFormatError::Malformed)
}

pub(crate) fn checkpoint_turn_authority_json(authority: &TurnAuthority) -> Value {
    let mut value = turn_authority_json(authority);
    if authority.credential_source == Some(CredentialSource::HostManaged) {
        value["credential_source"] = Value::String(HOST_BOUND_SOURCE.to_owned());
    }
    value
}

pub(crate) fn parse_checkpoint_turn_authority(value: &Value) -> Result<TurnAuthority, SessionFormatError> {
    if value.get("credential_source").and_then(Value::as_str) != Some(HOST_BOUND_SOURCE) {
        return parse_extended_turn_authority(value);
    }
    let object = exact_object(
        value,
        &["provider", "model", "credential_source", "credential_identity"],
    )?;
    let identity = object
        .get("credential_identity")
        .and_then(Value::as_str)
        .ok_or(SessionFormatError::Malformed)
        .and_then(parse_credential_identity)?;
    if Some(identity) == CredentialAuthority::derive(CredentialSource::HostManaged, None) {
        return Err(SessionFormatError::Malformed);
    }
    let mut route = value.clone();
    route["credential_source"] = Value::Null;
    route["credential_identity"] = Value::Null;
    let mut authority = parse_turn_authority(&route)?;
    if matches!(authority.provider, ProviderId::Configured(id) if !id.is_bound()) {
        return Err(SessionFormatError::Malformed);
    }
    authority.credential_source = Some(CredentialSource::HostManaged);
    authority.credential_identity = Some(identity);
    Ok(authority)
}

#[cfg(test)]
#[path = "turn_authority_tests.rs"]
mod tests;
