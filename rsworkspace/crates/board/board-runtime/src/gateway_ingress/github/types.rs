use std::collections::BTreeMap;

use board_domain::thread::{ActorProfile, ConnectorActor, ConnectorActorKind, Content, Labels};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::constants::VERSION_CONTEXT_PREFIX;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitHubActor {
    id: u64,
    login: String,
    bot: bool,
}

impl GitHubActor {
    pub fn new(id: u64, login: String, kind: Option<&str>) -> Result<Self, GitHubActorError> {
        if id == 0 || login.trim().is_empty() || login.contains('\0') {
            return Err(GitHubActorError);
        }
        Ok(Self {
            id,
            login,
            bot: kind == Some("Bot"),
        })
    }

    pub fn handle(&self) -> String {
        format!("github:user:{}", self.id)
    }

    pub fn connector_actor(&self) -> ConnectorActor {
        ConnectorActor {
            handle: self.handle(),
            kind: if self.bot {
                ConnectorActorKind::Bot
            } else {
                ConnectorActorKind::Person
            }
            .into(),
            profile: ActorProfile {
                name: self.login.clone(),
                avatar: None,
                workflow_repository: None,
                workflow_repository_id: None,
            }
            .into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid GitHub actor")]
pub struct GitHubActorError;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GitHubVersion {
    pub updated_at: DateTime<Utc>,
    pub head_sha: Option<String>,
}

impl GitHubVersion {
    pub fn new(updated_at: DateTime<Utc>, head_sha: Option<String>) -> Self {
        Self { updated_at, head_sha }
    }

    pub fn context(&self) -> Result<String, GitHubVersionError> {
        Ok(format!(
            "{VERSION_CONTEXT_PREFIX}{}",
            serde_json::to_string(self).map_err(|_| GitHubVersionError)?
        ))
    }

    pub fn from_context(context: Option<&str>) -> Option<Self> {
        let encoded = context?.strip_prefix(VERSION_CONTEXT_PREFIX)?;
        serde_json::from_str(encoded).ok()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("could not encode the GitHub mirror version")]
pub struct GitHubVersionError;

#[derive(Clone, Debug)]
pub struct GitHubImport {
    pub external_channel: String,
    pub thread: String,
    pub message: String,
    pub actor: GitHubActor,
    pub content: Content,
    pub labels: BTreeMap<String, String>,
    pub version: GitHubVersion,
}

#[derive(Clone, Debug)]
pub enum GitHubTarget {
    Root,
    Reply { message: String },
}

#[derive(Clone, Debug)]
pub enum GitHubChangeAction {
    Edit {
        content: Content,
    },
    Labels {
        labels: BTreeMap<String, String>,
        head_change: bool,
    },
    Delete,
}

#[derive(Clone, Debug)]
pub struct GitHubChange {
    pub external_channel: String,
    pub thread: String,
    pub target: GitHubTarget,
    pub actor: GitHubActor,
    pub version: GitHubVersion,
    pub action: GitHubChangeAction,
}

#[derive(Clone, Debug)]
pub enum GitHubCommand {
    ImportRoot(GitHubImport),
    ImportReply(GitHubImport),
    Change(GitHubChange),
}

pub fn labels_from_map(labels: &BTreeMap<String, String>) -> Labels {
    labels.iter().map(|(key, value)| (key.clone(), value.clone())).collect()
}
