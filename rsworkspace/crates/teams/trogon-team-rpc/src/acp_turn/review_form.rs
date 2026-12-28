//! Closed ACP review-focus elicitation form: exact match and answer only.
//!
//! Accepts only the host-owned form for this turn. Alternate modes, scopes,
//! text, labels, defaults, unknown properties, and unbound `_meta` fail closed.
//! Answering never grants tools or changes approval requirements.

use std::collections::BTreeMap;

use super::constants::{FOCUS_VALUES, META_REVIEW_NONCE, REVIEW_FIELD as FOCUS, REVIEW_MESSAGE as MESSAGE};
use agent_client_protocol::v1::schema::{
    CreateElicitationRequest, CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction,
    ElicitationContentValue, ElicitationFormMode, ElicitationSchema, ElicitationSessionScope, StringPropertySchema,
};
use serde_json::Value;

/// True only when `request` is the closed review form for `session` bound to `nonce`.
pub(super) fn matches_review(request: &CreateElicitationRequest, session: &str, nonce: &str) -> bool {
    let property = StringPropertySchema::new().enum_values(FOCUS_VALUES.map(str::to_owned).to_vec());
    let schema = ElicitationSchema::new().property(FOCUS, property, true);
    let form = ElicitationFormMode::new(ElicitationSessionScope::new(session.to_owned()), schema);
    let mut meta = serde_json::Map::new();
    meta.insert(META_REVIEW_NONCE.to_owned(), Value::String(nonce.to_owned()));
    *request == CreateElicitationRequest::new(form, MESSAGE).meta(meta)
}

/// Accept only the three closed focus values; decline every other choice.
pub(super) fn review_answer(choice: Option<&str>) -> CreateElicitationResponse {
    match choice {
        Some(value) if FOCUS_VALUES.contains(&value) => {
            let mut content = BTreeMap::new();
            content.insert(FOCUS.to_owned(), ElicitationContentValue::from(value));
            CreateElicitationResponse::new(ElicitationAcceptAction::new().content(content))
        }
        _ => CreateElicitationResponse::new(ElicitationAction::Decline),
    }
}

#[cfg(test)]
mod tests;
