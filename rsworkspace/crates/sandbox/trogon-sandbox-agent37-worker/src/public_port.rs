use serde::Deserialize;

/// A port an instance publishes at a permanent public URL.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize)]
pub struct PublicPort {
    pub port: u16,
    pub url: String,
}
