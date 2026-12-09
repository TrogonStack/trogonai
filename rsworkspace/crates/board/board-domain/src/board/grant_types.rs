use super::{ChannelPattern, Grant, Grantee, Permission, Permissions, Principal};
use crate::{board_error::BoardError, constants::GRANT_RECIPIENT_LIMIT};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GrantCan {
    All,
    Explicit(Vec<Permission>),
    Native(Permissions),
}

impl GrantCan {
    pub fn effective(&self) -> Permissions {
        match self {
            Self::Native(permissions) => permissions.clone(),
            Self::All => [
                Permission::Read,
                Permission::Post,
                Permission::React,
                Permission::Label,
                Permission::Manage,
            ]
            .into_iter()
            .collect(),
            Self::Explicit(permissions) if permissions.contains(&Permission::Manage) => Self::All.effective(),
            Self::Explicit(permissions) => {
                let mut can: Permissions = permissions.iter().copied().collect();
                if can.contains(&Permission::React) || can.contains(&Permission::Label) {
                    can.insert(Permission::Read);
                }
                can
            }
        }
    }
}

pub type GrantRules = BTreeMap<ChannelPattern, GrantCan>;
pub type GrantScope = BTreeMap<ChannelPattern, Permissions>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantBundle {
    pub id: String,
    pub grantees: Vec<Grantee>,
    pub can: GrantRules,
    #[serde(default)]
    pub match_subject_first: bool,
}

#[derive(Debug, Error)]
pub enum GrantWriteError {
    #[error(transparent)]
    Board(#[from] BoardError),
    #[error("grant changes require manage throughout their reach")]
    Denied,
    #[error("this change would remove your grant management access")]
    Lockout,
    #[error("the grant is already absent")]
    AlreadyRevoked,
    #[error("a grant must name one to 32 principals and at least one pattern")]
    Invalid,
    #[error("the grant does not name the recipient to remove")]
    NotInGrant,
    #[error("the update would remove every recipient; revoke the grant instead")]
    Empty,
    #[error("board state is invalid")]
    InvalidState,
}

pub fn is_project_id(project: &str) -> bool {
    project.len() <= 200
        && project
            .strip_prefix("prj_")
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

pub fn project_workload_id(project: &str, environment: &str) -> Option<String> {
    (is_project_id(project) && valid_environment(environment))
        .then(|| format!("vercel:project:{project}:{environment}"))
}

fn valid_environment(environment: &str) -> bool {
    !environment.is_empty()
        && environment.encode_utf16().count() <= 100
        && !environment.contains(':')
        && !environment.chars().any(char::is_whitespace)
}

pub fn project_workload(id: &str) -> Option<(&str, &str)> {
    let (project, environment) = id.strip_prefix("vercel:project:")?.split_once(':')?;
    (is_project_id(project) && valid_environment(environment)).then_some((project, environment))
}

impl GrantBundle {
    pub(super) fn validate(&self) -> Result<(), GrantWriteError> {
        let mut projects = BTreeSet::new();
        let mut teams = BTreeSet::new();
        let mut count = 0;
        for grantee in &self.grantees {
            match grantee {
                Grantee::Individual(Principal::Workload(id)) => {
                    count +=
                        usize::from(project_workload(id.as_str()).is_none_or(|(project, _)| projects.insert(project)));
                }
                Grantee::VercelProject { project_id, .. } => {
                    count += usize::from(projects.insert(project_id.as_str()));
                }
                Grantee::VercelProjects { team, .. } => count += usize::from(teams.insert(team)),
                _ => count += 1,
            }
        }
        if !(1..=GRANT_RECIPIENT_LIMIT).contains(&count) || self.can.is_empty() {
            return Err(GrantWriteError::Invalid);
        }
        Ok(())
    }
}

impl From<&Grant> for GrantBundle {
    fn from(grant: &Grant) -> Self {
        let can = GrantCan::Native(grant.permissions.clone());
        Self {
            id: grant.id.clone(),
            grantees: vec![grant.grantee.clone()],
            can: BTreeMap::from([(grant.pattern.clone(), can)]),
            match_subject_first: false,
        }
    }
}
