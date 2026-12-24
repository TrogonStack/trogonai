//! Typed JSON bodies the local host exchanges with the Console and the key exchange.
use serde::Serialize;

#[derive(Serialize)]
pub(super) struct ErrorBody<'a> {
    pub error: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Ready<'a> {
    pub origin: &'a str,
    pub organization: &'a str,
    pub environment: &'a str,
    pub display_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<&'a str>,
}

#[derive(Serialize)]
pub(super) struct KeyExchange<'a> {
    pub code: &'a str,
    pub code_verifier: &'a str,
    pub code_challenge_method: &'static str,
}

/// A connection state report; absent fields are omitted from the JSON.
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct State<'a> {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_reconnection: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

pub(super) struct Account {
    pub label: &'static str,
    pub slot: &'static str,
    pub provider: &'static str,
}

impl Account {
    pub(super) fn to_value(&self) -> serde_json::Value {
        serde_json::Value::from_iter([("label", self.label), ("slot", self.slot), ("provider", self.provider)])
    }
}
