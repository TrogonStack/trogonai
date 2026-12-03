use crate::{
    board::{GithubIdentity, Permissions, Principal},
    filter::EventFilter,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A durable identity reference. Group membership and the role cap are resolved at dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub principal: Principal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<Box<GithubIdentity>>,
    pub profile: Option<String>,
    pub delegated_cap: Option<Permissions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_until: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", content = "destination", rename_all = "snake_case")]
pub enum Target {
    Nats(String),
    Http(url::Url),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watcher {
    pub id: String,
    #[serde(default)]
    pub filter: EventFilter,
    pub target: Target,
    pub owner: Owner,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum WatcherError {
    #[error("invalid watcher id")]
    Id,
    #[error("invalid watcher delivery target")]
    Target,
    #[error("watcher id already exists")]
    Exists,
    #[error("watcher id does not exist")]
    Missing,
}

impl Watcher {
    pub fn validate(&self) -> Result<(), WatcherError> {
        if self.id.is_empty()
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(WatcherError::Id);
        }
        let valid = match &self.target {
            Target::Nats(subject) => {
                !subject.starts_with('$')
                    && !subject.starts_with("board.v1.")
                    && !subject.split('.').any(|token| {
                        token.is_empty()
                            || token
                                .chars()
                                .any(|c| matches!(c, '*' | '>') || c.is_whitespace() || c.is_control())
                    })
            }
            Target::Http(url) => {
                matches!(url.scheme(), "http" | "https")
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            }
        };
        if valid { Ok(()) } else { Err(WatcherError::Target) }
    }
}
