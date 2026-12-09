use serde::Deserialize;

/// A port a machine publishes at a public URL.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicPort {
    pub port: u16,
    pub url: String,
    #[serde(default)]
    pub access: String,
}
