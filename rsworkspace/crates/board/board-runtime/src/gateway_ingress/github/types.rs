use std::collections::BTreeMap;

use board_domain::thread::{ActorProfile, ConnectorActor, ConnectorActorKind, Content, Labels};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::constants::VERSION_CONTEXT_PREFIX;
use crate::github_automation::GitHubAutomationInbound;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitHubActor {
    id: u64,
    login: String,
    bot: bool,
    avatar: Option<String>,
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
            avatar: None,
        })
    }

    /// Shows `avatar` for the actor when it is an HTTPS URL.
    pub fn with_avatar(mut self, avatar: Option<&str>) -> Self {
        self.avatar = avatar
            .filter(|avatar| avatar.starts_with("https://") && avatar.len() <= 2048 && !avatar.contains('\0'))
            .map(str::to_owned);
        self
    }

    pub fn handle(&self) -> String {
        format!("github:user:{}", self.id)
    }

    pub const fn is_bot(&self) -> bool {
        self.bot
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
                avatar: self.avatar.clone(),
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
    pub links: Vec<GitHubLink>,
}

/// An issue, pull request, comment or review a body links to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitHubLink {
    pub url: String,
    /// Where the linked item lives on Board, when it is in the webhook's repository.
    pub target: Option<GitHubLinkTarget>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitHubLinkTarget {
    /// The external threads the item can be, tried in order.
    pub threads: Vec<String>,
    pub message: GitHubTarget,
}

#[derive(Clone, Debug, Eq, PartialEq)]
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
    /// Replaces the items the message links to after its body changes.
    Links {
        links: Vec<GitHubLink>,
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
    Automation(GitHubAutomationInbound),
}

pub fn labels_from_map(labels: &BTreeMap<String, String>) -> Labels {
    labels.iter().map(|(key, value)| (key.clone(), value.clone())).collect()
}
