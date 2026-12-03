use crate::watcher::{Watcher, WatcherError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

mod grant_writes;
pub use grant_writes::{
    GRANT_RECIPIENT_LIMIT, GrantBundle, GrantCan, GrantChange, GrantRemoval, GrantRules, GrantScope, GrantWriteError,
    is_project_id, project_workload, project_workload_id,
};
use trogon_decider::{Decider, Decision, Evolve, WritePrecondition};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BoardError {
    #[error(transparent)]
    Watcher(#[from] WatcherError),
    #[error("invalid channel path")]
    InvalidChannel,
    #[error("board, principal, group, or grant name is empty")]
    EmptyName,
    #[error("board already exists")]
    BoardExists,
    #[error("board does not exist")]
    BoardMissing,
    #[error("channel already exists")]
    ChannelExists,
    #[error("grant id already exists")]
    GrantExists,
    #[error("grant id does not exist")]
    GrantMissing,
    #[error("invalid connector sync key")]
    InvalidConnectorSyncKey,
    #[error("connector sync channel does not exist")]
    ConnectorSyncChannelMissing,
    #[error("connector sync key already belongs to another workload in this channel")]
    ConnectorSyncConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ChannelPath(String);

impl ChannelPath {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ChannelPath {
    type Error = BoardError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.contains('*')
            || value.chars().any(char::is_control)
            || value
                .split('/')
                .any(|s| s.trim().is_empty() || s.trim() != s || matches!(s, "." | ".."))
        {
            return Err(BoardError::InvalidChannel);
        }
        Ok(Self(value))
    }
}

impl From<ChannelPath> for String {
    fn from(path: ChannelPath) -> Self {
        path.0
    }
}

impl std::str::FromStr for ChannelPath {
    type Err = BoardError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.to_owned().try_into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum ChannelPattern {
    Everywhere,
    Subtree(ChannelPath),
    Exact(ChannelPath),
}

impl TryFrom<String> for ChannelPattern {
    type Error = BoardError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        if s == "*" {
            Ok(Self::Everywhere)
        } else if let Some(root) = s.strip_suffix('/') {
            Ok(Self::Subtree(root.parse()?))
        } else {
            Ok(Self::Exact(s.try_into()?))
        }
    }
}

impl From<ChannelPattern> for String {
    fn from(pattern: ChannelPattern) -> String {
        match pattern {
            ChannelPattern::Everywhere => "*".into(),
            ChannelPattern::Subtree(path) => format!("{}/", path.as_str()),
            ChannelPattern::Exact(path) => path.into(),
        }
    }
}

impl ChannelPattern {
    pub fn matches(&self, path: &ChannelPath) -> bool {
        self.specificity(path).is_some()
    }

    pub fn covers(&self, target: &Self) -> bool {
        self.rank_at(target).is_some()
    }

    pub fn rank_at(&self, target: &Self) -> Option<(u8, usize)> {
        match target {
            Self::Everywhere if matches!(self, Self::Everywhere) => Some((0, 0)),
            Self::Subtree(path) if !matches!(self, Self::Exact(_)) => self.specificity(path),
            Self::Exact(path) => self.specificity(path),
            _ => None,
        }
    }

    fn specificity(&self, path: &ChannelPath) -> Option<(u8, usize)> {
        match self {
            Self::Everywhere => Some((0, 0)),
            Self::Subtree(root)
                if path == root
                    || path
                        .as_str()
                        .strip_prefix(root.as_str())
                        .is_some_and(|rest| rest.starts_with('/')) =>
            {
                Some((1, root.as_str().len()))
            }
            Self::Exact(exact) if path == exact => Some((2, 0)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PrincipalId(String);

impl PrincipalId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PrincipalId {
    type Error = BoardError;

    fn try_from(value: String) -> Result<Self, BoardError> {
        if value.trim().is_empty() {
            return Err(BoardError::EmptyName);
        }
        Ok(Self(value))
    }
}

impl From<PrincipalId> for String {
    fn from(id: PrincipalId) -> Self {
        id.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Principal {
    Person(PrincipalId),
    Workload(PrincipalId),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubGrant {
    pub repository: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
}

impl GithubGrant {
    pub fn is_narrowed(&self) -> bool {
        self.workflow.is_some() || self.branch.is_some() || self.event.is_some()
    }

    fn matches_identity(&self, identity: &GithubIdentity) -> bool {
        let repository_matches = self.repository_id.as_ref().map_or_else(
            || self.repository == identity.repository,
            |id| id == &identity.repository_id,
        );
        repository_matches
            && self.workflow.as_ref().is_none_or(|workflow| {
                identity
                    .workflow_ref
                    .as_deref()
                    .zip(identity.git_ref.as_deref())
                    .is_some_and(|(workflow_ref, git_ref)| {
                        workflow_ref == format!("{}/{workflow}@{git_ref}", identity.repository)
                    })
            })
            && self.branch.as_deref().is_none_or(|branch| {
                identity
                    .git_ref
                    .as_deref()
                    .and_then(|git_ref| git_ref.strip_prefix("refs/heads/"))
                    == Some(branch)
            })
            && self
                .event
                .as_deref()
                .is_none_or(|event| identity.event.as_deref() == Some(event))
    }

    fn removes(&self, candidate: &Self) -> bool {
        self.repository == candidate.repository
            && self
                .workflow
                .as_ref()
                .is_none_or(|workflow| candidate.workflow.as_ref() == Some(workflow))
            && self
                .branch
                .as_ref()
                .is_none_or(|branch| candidate.branch.as_ref() == Some(branch))
            && self
                .event
                .as_ref()
                .is_none_or(|event| candidate.event.as_ref() == Some(event))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grantee {
    Individual(Principal),
    Github(Box<GithubGrant>),
    Group(String),
    AllPeople,
    AllWorkloads,
    VercelProject {
        project_id: String,
        name: Option<String>,
        team: String,
        environment: String,
        principal: Principal,
    },
    VercelProjects {
        team: String,
        environment: String,
    },
    VercelApp {
        team: String,
        client_id: String,
        name: Option<String>,
        principal: Principal,
    },
    VercelApps {
        team: String,
    },
    Everyone,
}

pub fn vercel_projects_group(team: &str, environment: &str) -> String {
    format!("vercel:projects:{team}:{environment}")
}

pub fn vercel_apps_group(team: &str) -> String {
    format!("vercel:apps:{team}")
}

impl Grantee {
    pub fn membership_group(&self) -> Option<std::borrow::Cow<'_, str>> {
        match self {
            Self::Group(group) => Some(group.as_str().into()),
            Self::VercelProject { team, environment, .. } | Self::VercelProjects { team, environment } => {
                Some(vercel_projects_group(team, environment).into())
            }
            Self::VercelApp { team, .. } | Self::VercelApps { team } => Some(vercel_apps_group(team).into()),
            _ => None,
        }
    }

    fn proximity(&self, caller: &AccessContext) -> Option<GrantLevel> {
        match self {
            Self::Individual(principal) if principal == &caller.principal => Some(GrantLevel::Principal),
            Self::Github(grant)
                if matches!(caller.principal, Principal::Workload(_))
                    && caller
                        .github
                        .as_deref()
                        .is_some_and(|identity| grant.matches_identity(identity)) =>
            {
                Some(GrantLevel::Principal)
            }
            Self::Group(group) if caller.groups.contains(group) => Some(GrantLevel::Group),
            Self::AllPeople if matches!(caller.principal, Principal::Person(_)) => Some(GrantLevel::Group),
            Self::AllWorkloads if matches!(caller.principal, Principal::Workload(_)) => Some(GrantLevel::Group),
            Self::VercelProjects { team, environment }
                if matches!(caller.principal, Principal::Workload(_))
                    && caller.groups.contains(&vercel_projects_group(team, environment)) =>
            {
                Some(GrantLevel::Group)
            }
            Self::VercelProject {
                team,
                environment,
                principal,
                ..
            } if caller.principal == *principal
                && matches!(principal, Principal::Workload(_))
                && caller.groups.contains(&vercel_projects_group(team, environment)) =>
            {
                Some(GrantLevel::Principal)
            }
            Self::VercelApp { team, principal, .. }
                if caller.principal == *principal
                    && matches!(principal, Principal::Workload(_))
                    && caller.groups.contains(&vercel_apps_group(team)) =>
            {
                Some(GrantLevel::Principal)
            }
            Self::VercelApps { team }
                if matches!(caller.principal, Principal::Workload(_))
                    && caller.groups.contains(&vercel_apps_group(team)) =>
            {
                Some(GrantLevel::Group)
            }
            Self::Everyone => Some(GrantLevel::Everyone),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantLevel {
    Everyone,
    Group,
    Principal,
}

pub struct GrantExplanation {
    pub decision: AccessDecision,
    pub over: Vec<ChannelPattern>,
    pub level: Option<GrantLevel>,
    pub role_limited: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Read,
    Post,
    Label,
    Manage,
    React,
}

pub type Permissions = BTreeSet<Permission>;

/// Claims retained after the gateway verifies a GitHub Actions credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubIdentity {
    pub repository: String,
    pub repository_id: String,
    pub workflow_ref: Option<String>,
    pub git_ref: Option<String>,
    pub event: Option<String>,
}

/// Constructed by the service from authenticated claims and the principal graph.
#[derive(Debug, Clone)]
pub struct AccessContext {
    pub principal: Principal,
    pub github: Option<Box<GithubIdentity>>,
    pub groups: BTreeSet<String>,
    pub role_cap: Permissions,
    pub delegated_cap: Option<Permissions>,
}

impl AccessContext {
    pub fn narrow(&self, allowed: &Permissions) -> Self {
        let mut narrowed = self.clone();
        narrowed.delegated_cap = Some(match &self.delegated_cap {
            Some(cap) => cap.intersection(allowed).copied().collect(),
            None => allowed.clone(),
        });
        narrowed
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub id: String,
    pub pattern: ChannelPattern,
    pub grantee: Grantee,
    pub permissions: Permissions,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessDecision {
    pub pattern: Option<ChannelPattern>,
    pub grant_ids: Vec<String>,
    pub permissions: Permissions,
}

impl AccessDecision {
    pub fn allows_reply(&self) -> bool {
        self.permissions.contains(&Permission::Read) && self.permissions.contains(&Permission::Post)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorSyncGrant {
    pub channel: ChannelPath,
    pub workload_id: PrincipalId,
    pub key: String,
    pub enabled: bool,
}

impl ConnectorSyncGrant {
    pub fn valid_key(key: &str) -> bool {
        (1..=64).contains(&key.len())
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BoardEvent {
    Created { name: String },
    ChannelCreated { path: ChannelPath },
    Granted(Grant),
    GrantBundleCreated { grant: GrantBundle, at: i64 },
    GrantBundleUpdated { grant: GrantBundle, at: i64 },
    ConnectorSyncChanged(ConnectorSyncGrant),
    Revoked { grant_id: String },
    WatcherRegistered(Box<Watcher>),
    WatcherRevoked { id: String },
}

impl BoardEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Created { .. } => "board.created",
            Self::ChannelCreated { .. } => "channel.created",
            Self::Granted(_) | Self::GrantBundleCreated { .. } => "grant.created",
            Self::GrantBundleUpdated { .. } => "grant.updated",
            Self::Revoked { .. } => "grant.revoked",
            Self::ConnectorSyncChanged(_) => "connector.sync_changed",
            Self::WatcherRegistered(_) => "watcher.registered",
            Self::WatcherRevoked { .. } => "watcher.revoked",
        }
    }
}

impl trogon_decider_runtime::EventIdentity for BoardEvent {}

impl trogon_decider::EventType for BoardEvent {
    type Error = std::convert::Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(self.kind())
    }
}

impl trogon_decider::EventEncode for BoardEvent {
    type Error = serde_json::Error;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

impl trogon_decider::EventDecode for BoardEvent {
    type Error = serde_json::Error;
    fn decode(data: trogon_decider::EventData<'_>) -> Result<trogon_decider::EventDecodeOutcome<Self>, Self::Error> {
        if !matches!(
            data.event_type,
            "board.created"
                | "channel.created"
                | "grant.created"
                | "grant.updated"
                | "grant.revoked"
                | "connector.sync_changed"
                | "watcher.registered"
                | "watcher.revoked"
        ) {
            return Ok(trogon_decider::EventDecodeOutcome::Skipped);
        }
        let event: Self = serde_json::from_slice(data.payload)?;
        if event.kind() != data.event_type {
            return Err(serde::de::Error::custom(
                "board event payload differs from stored event type",
            ));
        }
        Ok(trogon_decider::EventDecodeOutcome::Decoded(event))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BoardAction {
    Create { name: String },
    CreateChannel { path: ChannelPath },
    Grant(Grant),
    SetConnectorSync(ConnectorSyncGrant),
    Revoke { grant_id: String },
    RegisterWatcher(Box<Watcher>),
    RevokeWatcher { id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardCommand {
    pub board_id: String,
    pub action: BoardAction,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    name: Option<String>,
    channels: BTreeSet<ChannelPath>,
    grants: BTreeMap<String, Grant>,
    #[serde(default)]
    grant_bundles: BTreeMap<String, GrantBundle>,
    #[serde(default)]
    watchers: BTreeMap<String, Watcher>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    connector_sync: BTreeMap<ChannelPath, BTreeMap<String, PrincipalId>>,
}

struct GrantEntry<'a> {
    id: &'a str,
    pattern: &'a ChannelPattern,
    grantee: &'a Grantee,
    can: EntryPermissions<'a>,
    match_subject_first: bool,
}

enum EntryPermissions<'a> {
    Native(&'a Permissions),
    Bundle(&'a GrantCan),
}

impl GrantEntry<'_> {
    fn permissions(&self) -> std::borrow::Cow<'_, Permissions> {
        match self.can {
            EntryPermissions::Native(can) => std::borrow::Cow::Borrowed(can),
            EntryPermissions::Bundle(can) => std::borrow::Cow::Owned(can.effective()),
        }
    }
}

impl Board {
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
    pub fn channels(&self) -> &BTreeSet<ChannelPath> {
        &self.channels
    }
    pub fn watchers(&self) -> &BTreeMap<String, Watcher> {
        &self.watchers
    }

    pub fn connector_sync_workload(&self, channel: &ChannelPath, key: &str) -> Option<&PrincipalId> {
        self.connector_sync.get(channel)?.get(key)
    }

    pub fn grants(&self) -> impl Iterator<Item = &Grant> {
        self.grants.values()
    }

    pub fn grant_bundles(&self) -> impl Iterator<Item = &GrantBundle> {
        self.grant_bundles.values()
    }

    pub fn grant_bundle(&self, id: &str) -> Option<GrantBundle> {
        self.grant_bundles
            .get(id)
            .cloned()
            .or_else(|| self.grants.get(id).map(GrantBundle::from))
    }

    pub fn grantees(&self) -> impl Iterator<Item = &Grantee> {
        self.grants()
            .map(|grant| &grant.grantee)
            .chain(self.grant_bundles().flat_map(|grant| &grant.grantees))
    }

    fn has_grant(&self, id: &str) -> bool {
        self.grants.contains_key(id) || self.grant_bundles.contains_key(id)
    }

    fn grant_patterns(&self) -> impl Iterator<Item = &ChannelPattern> {
        self.grants()
            .map(|grant| &grant.pattern)
            .chain(self.grant_bundles().flat_map(|grant| grant.can.keys()))
    }

    fn grant_entries(&self) -> impl Iterator<Item = GrantEntry<'_>> {
        self.grants()
            .map(|grant| GrantEntry {
                id: &grant.id,
                pattern: &grant.pattern,
                grantee: &grant.grantee,
                can: EntryPermissions::Native(&grant.permissions),
                match_subject_first: false,
            })
            .chain(self.grant_bundles().flat_map(|grant| {
                grant.can.iter().flat_map(move |(pattern, can)| {
                    grant.grantees.iter().map(move |grantee| GrantEntry {
                        id: &grant.id,
                        pattern,
                        grantee,
                        can: EntryPermissions::Bundle(can),
                        match_subject_first: grant.match_subject_first,
                    })
                })
            }))
    }

    pub fn decide(&self, action: &BoardAction) -> Result<BoardEvent, BoardError> {
        match action {
            BoardAction::Create { .. } if self.name.is_some() => Err(BoardError::BoardExists),
            BoardAction::Create { name } if name.trim().is_empty() => Err(BoardError::EmptyName),
            BoardAction::Create { name } => Ok(BoardEvent::Created { name: name.clone() }),
            _ if self.name.is_none() => Err(BoardError::BoardMissing),
            BoardAction::CreateChannel { path } if self.channels.contains(path) => Err(BoardError::ChannelExists),
            BoardAction::CreateChannel { path } => Ok(BoardEvent::ChannelCreated { path: path.clone() }),
            BoardAction::Grant(grant) if self.has_grant(&grant.id) => Err(BoardError::GrantExists),
            BoardAction::Grant(grant)
                if grant.id.trim().is_empty()
                    || matches!(&grant.grantee, Grantee::Group(group) if group.trim().is_empty()) =>
            {
                Err(BoardError::EmptyName)
            }
            BoardAction::Grant(grant) => Ok(BoardEvent::Granted(grant.clone())),
            BoardAction::Revoke { grant_id } if self.has_grant(grant_id) => Ok(BoardEvent::Revoked {
                grant_id: grant_id.clone(),
            }),
            BoardAction::SetConnectorSync(change) => {
                if !self.channels.contains(&change.channel) {
                    return Err(BoardError::ConnectorSyncChannelMissing);
                }
                if !ConnectorSyncGrant::valid_key(&change.key) {
                    return Err(BoardError::InvalidConnectorSyncKey);
                }
                if self
                    .connector_sync_workload(&change.channel, &change.key)
                    .is_some_and(|current| current != &change.workload_id)
                {
                    return Err(BoardError::ConnectorSyncConflict);
                }
                Ok(BoardEvent::ConnectorSyncChanged(change.clone()))
            }
            BoardAction::RegisterWatcher(watcher) => {
                watcher.validate()?;
                if self.watchers.contains_key(&watcher.id) {
                    return Err(WatcherError::Exists.into());
                }
                Ok(BoardEvent::WatcherRegistered(watcher.clone()))
            }
            BoardAction::RevokeWatcher { id } => {
                if !self.watchers.contains_key(id) {
                    return Err(WatcherError::Missing.into());
                }
                Ok(BoardEvent::WatcherRevoked { id: id.clone() })
            }
            BoardAction::Revoke { .. } => Err(BoardError::GrantMissing),
        }
    }

    pub fn apply(&mut self, event: &BoardEvent) {
        match event {
            BoardEvent::Created { name } => self.name = Some(name.clone()),
            BoardEvent::ChannelCreated { path } => {
                self.channels.insert(path.clone());
            }
            BoardEvent::Granted(grant) => {
                self.grants.insert(grant.id.clone(), grant.clone());
            }
            BoardEvent::GrantBundleCreated { grant, .. } | BoardEvent::GrantBundleUpdated { grant, .. } => {
                self.grants.remove(&grant.id);
                self.grant_bundles.insert(grant.id.clone(), grant.clone());
            }
            BoardEvent::ConnectorSyncChanged(change) => {
                if change.enabled {
                    self.connector_sync
                        .entry(change.channel.clone())
                        .or_default()
                        .insert(change.key.clone(), change.workload_id.clone());
                } else if let Some(keys) = self.connector_sync.get_mut(&change.channel) {
                    keys.remove(&change.key);
                    if keys.is_empty() {
                        self.connector_sync.remove(&change.channel);
                    }
                }
            }
            BoardEvent::WatcherRegistered(watcher) => {
                self.watchers.insert(watcher.id.clone(), (**watcher).clone());
            }
            BoardEvent::WatcherRevoked { id } => {
                self.watchers.remove(id);
            }
            BoardEvent::Revoked { grant_id } => {
                self.grants.remove(grant_id);
                self.grant_bundles.remove(grant_id);
            }
        }
    }

    pub fn admits_to_vercel_everyone(&self, caller: &AccessContext) -> bool {
        matches!(caller.principal, Principal::Person(_))
            || self
                .grantees()
                .any(|grantee| !matches!(grantee, Grantee::Everyone) && grantee.proximity(caller).is_some())
    }

    pub fn resolve(&self, caller: &AccessContext, channel: &ChannelPath) -> AccessDecision {
        self.resolve_patterns(caller, |pattern| pattern.specificity(channel))
    }

    pub fn explain(&self, caller: &AccessContext, channel: &ChannelPath) -> GrantExplanation {
        let decision = self.resolve(caller, channel);
        let mut others = BTreeMap::new();
        for grant in self.grant_entries() {
            if Some(grant.pattern) != decision.pattern.as_ref()
                && grant.grantee.proximity(caller).is_some()
                && let Some(rank) = grant.pattern.specificity(channel)
            {
                others.insert(rank, grant.pattern.clone());
            }
        }
        let deciding = || {
            self.grant_entries().filter(|grant| {
                Some(grant.pattern) == decision.pattern.as_ref() && decision.grant_ids.iter().any(|id| id == grant.id)
            })
        };
        let level = deciding().filter_map(|grant| grant.grantee.proximity(caller)).max();
        let role_limited = deciding()
            .any(|grant| grant.grantee.proximity(caller) == level && !grant.permissions().is_subset(&caller.role_cap));
        GrantExplanation {
            decision,
            over: others.into_values().rev().collect(),
            level,
            role_limited,
        }
    }

    pub fn resolve_board(&self, caller: &AccessContext) -> AccessDecision {
        self.resolve_patterns(caller, |pattern| {
            matches!(pattern, ChannelPattern::Everywhere).then_some((0, 0))
        })
    }

    /// The effective permissions at each pattern where the caller's access changes.
    pub fn access_summary(&self, caller: &AccessContext) -> BTreeMap<String, Permissions> {
        self.grant_patterns()
            .filter_map(|scope| {
                let rank = |pattern: &ChannelPattern| pattern.rank_at(scope);
                let at_scope = self.resolve_patterns(caller, rank).permissions;
                let fallback = self
                    .resolve_patterns(caller, |pattern| (scope != pattern).then(|| rank(pattern)).flatten())
                    .permissions;
                (at_scope != fallback).then(|| (scope.clone().into(), at_scope))
            })
            .collect()
    }

    fn resolve_patterns(
        &self,
        caller: &AccessContext,
        specificity: impl Fn(&ChannelPattern) -> Option<(u8, usize)>,
    ) -> AccessDecision {
        self.resolve_grants(caller, specificity, |_| true)
    }

    fn resolve_grants(
        &self,
        caller: &AccessContext,
        specificity: impl Fn(&ChannelPattern) -> Option<(u8, usize)>,
        include: impl Fn(&Grantee) -> bool,
    ) -> AccessDecision {
        let admitted = std::cell::LazyCell::new(|| self.admits_to_vercel_everyone(caller));
        let applies = |grant: &GrantEntry<'_>| {
            include(grant.grantee)
                && (!grant.match_subject_first
                    || (grant.grantee.proximity(caller).is_some()
                        && (!matches!(grant.grantee, Grantee::Everyone) || *admitted)))
        };
        let Some((winning_pattern, rank)) = self
            .grant_entries()
            .filter(&applies)
            .filter_map(|grant| specificity(grant.pattern).map(|rank| (grant.pattern, rank)))
            .max_by_key(|(_, rank)| *rank)
        else {
            return AccessDecision::default();
        };
        let mut decision = AccessDecision {
            pattern: Some(winning_pattern.clone()),
            ..Default::default()
        };
        let mut closest = None;
        for grant in self
            .grant_entries()
            .filter(|grant| applies(grant) && specificity(grant.pattern) == Some(rank))
        {
            let Some(proximity) = grant.grantee.proximity(caller) else {
                continue;
            };
            if Some(proximity) < closest {
                continue;
            }
            if Some(proximity) > closest {
                closest = Some(proximity);
                decision.grant_ids.clear();
                decision.permissions.clear();
            }
            if !decision.grant_ids.iter().any(|id| id == grant.id) {
                decision.grant_ids.push(grant.id.to_owned());
            }
            decision.permissions.extend(grant.permissions().iter().copied());
        }
        decision.permissions.retain(|permission| {
            caller.role_cap.contains(permission)
                && caller.delegated_cap.as_ref().is_none_or(|cap| cap.contains(permission))
        });
        decision
    }
}

impl trogon_decider::StateSnapshot for Board {
    type Payload = Self;
}

impl AsRef<Self> for Board {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl trogon_decider_runtime::SnapshotType for Board {
    type Error = trogon_decider_runtime::InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<trogon_decider_runtime::SnapshotTypeName, Self::Error> {
        trogon_decider_runtime::SnapshotTypeName::new("board.board.v1")
    }
}

impl Evolve<BoardEvent> for Board {
    type Error = std::convert::Infallible;
    fn evolve(mut self, event: &BoardEvent) -> Result<Self, Self::Error> {
        self.apply(event);
        Ok(self)
    }
}

impl Decider for BoardCommand {
    type StreamId = str;
    type State = Board;
    type Event = BoardEvent;
    type DecideError = BoardError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.board_id
    }
    fn decide(state: &Board, command: &Self) -> Result<Decision<Self>, BoardError> {
        state.decide(&command.action).map(Decision::event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Permission::*;

    fn person(id: &str) -> Principal {
        Principal::Person(id.to_string().try_into().unwrap())
    }

    fn caller(id: &str) -> AccessContext {
        AccessContext {
            github: None,
            principal: person(id),
            groups: BTreeSet::from(["engineering".to_owned()]),
            role_cap: [Read, Post, Label, Manage].into(),
            delegated_cap: None,
        }
    }

    fn apply(board: &mut Board, action: BoardAction) {
        let event = board.decide(&action).unwrap();
        let roundtrip = serde_json::from_slice(&serde_json::to_vec(&event).unwrap()).unwrap();
        board.apply(&roundtrip);
    }

    fn board() -> Board {
        let mut board = Board::default();
        apply(
            &mut board,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        );
        board
    }

    fn grant(board: &mut Board, id: &str, pattern: &str, grantee: Grantee, permissions: &[Permission]) {
        apply(
            board,
            BoardAction::Grant(Grant {
                id: id.into(),
                pattern: pattern.to_string().try_into().unwrap(),
                grantee,
                permissions: permissions.iter().copied().collect(),
            }),
        );
    }

    #[test]
    fn a_private_pattern_without_a_caller_grant_never_falls_back_to_wildcard() {
        let mut board = board();
        grant(&mut board, "global", "*", Grantee::Everyone, &[Read, Post]);
        grant(
            &mut board,
            "alice",
            "security/",
            Grantee::Individual(person("alice")),
            &[Read],
        );
        let denied = board.resolve(&caller("bob"), &"security/incident".parse().unwrap());
        assert_eq!(
            denied.pattern,
            Some(ChannelPattern::Subtree("security".parse().unwrap()))
        );
        assert!(denied.grant_ids.is_empty());
        assert!(denied.permissions.is_empty());
    }

    #[test]
    fn codec_accepts_only_matching_board_envelopes() {
        use trogon_decider::{EventData, EventDecode, EventEncode};
        let event = BoardEvent::Created { name: "dev".into() };
        let bytes = event.encode().unwrap();
        assert_eq!(
            BoardEvent::decode(EventData::new("board.created", &bytes))
                .unwrap()
                .into_decoded(),
            Some(event)
        );
        assert!(BoardEvent::decode(EventData::new("grant.revoked", &bytes)).is_err());
        assert!(
            BoardEvent::decode(EventData::new("message.edited", b"unknown"))
                .unwrap()
                .into_decoded()
                .is_none()
        );
    }

    #[test]
    fn exact_beats_longest_matching_subtree_then_individual_beats_group() {
        let mut board = board();
        grant(&mut board, "wild", "*", Grantee::Everyone, &[Read, Post]);
        grant(&mut board, "security", "security/", Grantee::Everyone, &[]);
        grant(
            &mut board,
            "restricted",
            "security/private/",
            Grantee::Everyone,
            &[Read],
        );
        grant(
            &mut board,
            "alice",
            "security/",
            Grantee::Individual(person("alice")),
            &[Read, Post, Manage],
        );
        grant(&mut board, "exact", "security/private/a", Grantee::Everyone, &[Label]);
        let alice = caller("alice");
        let bob = caller("bob");
        let resolve = |who, path: &str| board.resolve(who, &path.parse().unwrap());
        assert_eq!(resolve(&bob, "security").grant_ids, ["security"]);
        assert!(resolve(&bob, "security/sub").permissions.is_empty());
        assert_eq!(resolve(&alice, "security/sub").grant_ids, ["alice"]);
        assert_eq!(resolve(&alice, "security/private/sub").grant_ids, ["restricted"]);
        assert_eq!(resolve(&alice, "security/private/a").grant_ids, ["exact"]);
        assert_eq!(resolve(&bob, "security-other").grant_ids, ["wild"]);
    }

    #[test]
    fn tied_grants_union_before_role_and_delegated_caps_and_revocation() {
        let mut board = board();
        grant(
            &mut board,
            "group",
            "*",
            Grantee::Group("engineering".into()),
            &[Read, Manage],
        );
        grant(&mut board, "people", "*", Grantee::AllPeople, &[Post]);
        grant(&mut board, "workloads", "*", Grantee::AllWorkloads, &[Label]);
        let mut subject = caller("bob");
        let channel = "dev".parse().unwrap();
        subject.role_cap = [Read, Post].into();
        let decision = board.resolve(&subject, &channel);
        assert_eq!(decision.grant_ids, ["group", "people"]);
        assert_eq!(decision.permissions, [Read, Post].into());
        assert!(decision.allows_reply());
        let narrowed = subject.narrow(&[Read].into()).narrow(&[Post, Read, Manage].into());
        assert_eq!(board.resolve(&narrowed, &channel).permissions, [Read].into());
        apply(
            &mut board,
            BoardAction::Revoke {
                grant_id: "group".into(),
            },
        );
        let decision = board.resolve(&subject, &channel);
        assert_eq!(decision.grant_ids, ["people"]);
        assert!(!decision.allows_reply());
        subject.principal = Principal::Workload("bob".to_owned().try_into().unwrap());
        assert_eq!(board.resolve(&subject, &channel).grant_ids, ["workloads"]);
    }

    #[test]
    fn channels_and_grants_require_a_board_and_reject_duplicate_writes() {
        let mut board = Board::default();
        let channel = BoardAction::CreateChannel {
            path: "dev/ci".parse().unwrap(),
        };
        assert_eq!(board.decide(&channel), Err(BoardError::BoardMissing));
        let create = BoardAction::Create { name: "CI".into() };
        apply(&mut board, create.clone());
        assert_eq!(board.decide(&create), Err(BoardError::BoardExists));
        apply(&mut board, channel.clone());
        assert_eq!(board.decide(&channel), Err(BoardError::ChannelExists));
        assert!(board.channels().contains(&"dev/ci".parse().unwrap()));
        let g = Grant {
            id: "ci".into(),
            pattern: ChannelPattern::Everywhere,
            grantee: Grantee::Everyone,
            permissions: [Read].into(),
        };
        apply(&mut board, BoardAction::Grant(g.clone()));
        assert_eq!(board.decide(&BoardAction::Grant(g)), Err(BoardError::GrantExists));
        apply(&mut board, BoardAction::Revoke { grant_id: "ci".into() });
        assert_eq!(
            board.decide(&BoardAction::Revoke { grant_id: "ci".into() }),
            Err(BoardError::GrantMissing)
        );
        assert_eq!(
            board.resolve(&caller("alice"), &"dev/ci".parse().unwrap()),
            AccessDecision::default()
        );
        for invalid in ["", "/", "dev//ci", "dev/", "*", "../ci", "dev\nci"] {
            assert!(invalid.parse::<ChannelPath>().is_err());
            assert!(serde_json::from_value::<ChannelPath>(invalid.into()).is_err());
        }
    }
}
