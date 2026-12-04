//! What an ACP protocol version 1 client sends, read into values.
//!
//! The parsers for the params and replies whose shape the protocol fixes.
//! What has to be read before a revision is settled, the method names and
//! `initialize`, is in [`crate::wire`].
//! What trogonai adds on top of the protocol is in [`crate::wire::trogonai`]. Reading is kept apart from what a
//! handler then does with the value, so that the shape of a revision's
//! requests is in one place.

use trogonai_harness_permissions::PromptAnswer;

/// Reads an outbound permission response's decision.
///
/// The client answers `{"outcome":{"outcome":"selected","optionId":"..."}}`
/// for a choice or `{"outcome":{"outcome":"cancelled"}}` for a dismissal.
/// Anything else, including an unrecognized `optionId`, parses to `None`
/// rather than a decision: the caller treats that the same as a denial, but
/// keeping the distinction here is what lets a caller tell "the client
/// refused" apart from "the client sent something the runtime cannot read".
#[must_use]
pub fn parse_permission_decision(root: &serde_json::Value) -> Option<PromptAnswer> {
    let outcome = root.get("outcome")?.as_object()?;
    let kind = outcome.get("outcome")?.as_str()?;
    if kind == "cancelled" {
        return Some(PromptAnswer::Deny);
    }
    if kind != "selected" {
        return None;
    }
    match outcome.get("optionId")?.as_str()? {
        "allow_once" => Some(PromptAnswer::Once),
        "allow_always" => Some(PromptAnswer::Always),
        "reject_once" => Some(PromptAnswer::Deny),
        _ => None,
    }
}

/// Why a request's params could not be read at all.
///
/// The text of each is what the client is told, so a handler answers with
/// the error's own words rather than restating them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidParamsError {
    /// The request carried no `params`.
    #[error("Missing params")]
    Missing,
    /// `params` was something other than a JSON object.
    #[error("Params must be object")]
    NotAnObject,
    /// A member the request requires was absent or was not a string.
    #[error("Missing {0}")]
    MissingMember(&'static str),
    /// A version 2 configuration value was of a type other than `id`. Every
    /// option this agent offers picks one of its values by id.
    #[error("value must be of type id")]
    NotAnIdValue,
    /// A version 2 `session/resume` named a replay cursor this agent does not
    /// support. Version 2 requires refusing it rather than resuming another
    /// way.
    #[error("replayFrom names a cursor this agent does not support")]
    UnsupportedReplayCursor,
}

/// The name this type had before the `Error` suffix.
pub type InvalidParams = InvalidParamsError;

pub(crate) fn required_text<'params>(
    root: &'params serde_json::Map<String, serde_json::Value>,
    member: &'static str,
) -> Result<&'params str, InvalidParamsError> {
    root.get(member)
        .and_then(serde_json::Value::as_str)
        .ok_or(InvalidParamsError::MissingMember(member))
}

/// A `session/set_mode` request, read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetModeRequest<'params> {
    /// The mode the client asked for.
    pub mode_id: &'params str,
    /// The whole params object, which also says which session is meant.
    pub params: &'params serde_json::Value,
}

/// Reads the params of `session/set_mode`.
///
/// # Errors
///
/// [`InvalidParamsError`] when there are no params, they are not an object, or
/// `modeId` is absent or not a string.
pub fn parse_set_mode(params: Option<&serde_json::Value>) -> Result<SetModeRequest<'_>, InvalidParamsError> {
    let params = params.ok_or(InvalidParamsError::Missing)?;
    let root = params.as_object().ok_or(InvalidParamsError::NotAnObject)?;
    Ok(SetModeRequest {
        mode_id: required_text(root, "modeId")?,
        params,
    })
}

/// A `session/set_config_option` request, read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetConfigOptionRequest<'params> {
    /// Which option to change.
    pub config_id: &'params str,
    /// What to change it to.
    pub value: &'params str,
    /// The whole params object, which also says which session is meant.
    pub params: &'params serde_json::Value,
}

/// Reads the params of `session/set_config_option`.
///
/// # Errors
///
/// [`InvalidParamsError`] when there are no params, they are not an object, or
/// `configId` or `value` is absent or not a string.
pub fn parse_set_config_option(
    params: Option<&serde_json::Value>,
) -> Result<SetConfigOptionRequest<'_>, InvalidParamsError> {
    let params = params.ok_or(InvalidParamsError::Missing)?;
    let root = params.as_object().ok_or(InvalidParamsError::NotAnObject)?;
    Ok(SetConfigOptionRequest {
        config_id: required_text(root, "configId")?,
        value: required_text(root, "value")?,
        params,
    })
}

/// The `configId` a `session/set_config_option` request names, when it
/// names one, for a caller that must route the request before reading it.
#[must_use]
pub fn config_option_id(params: Option<&serde_json::Value>) -> Option<&str> {
    params?.get("configId")?.as_str()
}

/// The session a request's params name, when they name one as a string.
#[must_use]
pub fn session_id(params: &serde_json::Value) -> Option<&str> {
    params.get("sessionId")?.as_str()
}

/// The session a request has to name.
///
/// Params that are present but are not an object are answered as naming no
/// session, not as malformed: that is what these requests have always said.
///
/// # Errors
///
/// [`InvalidParamsError::Missing`] with no params, and
/// [`InvalidParamsError::MissingMember`] when `sessionId` is absent or not a string.
pub fn required_session_id(params: Option<&serde_json::Value>) -> Result<&str, InvalidParamsError> {
    session_id(params.ok_or(InvalidParamsError::Missing)?).ok_or(InvalidParamsError::MissingMember("sessionId"))
}

/// The request a `$/cancel_request` notification asks to have cancelled,
/// as the client wrote its id.
#[must_use]
pub fn cancelled_request_id(params: Option<&serde_json::Value>) -> Option<&serde_json::Value> {
    params?.get("requestId")
}

#[cfg(test)]
mod tests;
