pub use crate::constants::GRANT_RECIPIENT_LIMIT;
use crate::watcher::{Watcher, WatcherError};
pub use crate::{
    ConnectorKey, ConnectorKeyError, ConnectorSourceBinding, ConnectorSourceChange, ExternalChannel,
    ExternalChannelError,
    board_error::BoardError,
    channel_path::ChannelPath,
    channel_pattern::ChannelPattern,
    github_identity::GithubIdentity,
    permission::{Permission, Permissions},
    principal::Principal,
    principal_id::PrincipalId,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};
pub use trogonai_proto::board::v1::BoardEvent;
pub use trogonai_proto::board::{BoardEventCase, state_v1, v1};

mod authorization_changes;
mod codec;
mod grant_types;
mod grant_writes;
mod snapshot_codec;
pub mod source_admission;
pub mod transfer_permits;
pub(crate) use codec::owner_to_proto;
use codec::*;
pub use grant_types::{
    GrantBundle, GrantCan, GrantRules, GrantScope, GrantWriteError, is_project_id, project_workload,
    project_workload_id,
};
pub use grant_writes::{GrantChange, GrantRemoval};
pub use snapshot_codec::BoardSnapshotDecodeError;
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, WritePrecondition};

pub fn valid_prefixed_ulid(value: &str, prefix: &str) -> bool {
    let Some(id) = value.strip_prefix(prefix) else {
        return false;
    };
    id.len() == 26
        && matches!(id.as_bytes()[0], b'0'..=b'7')
        && id.bytes().all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
}

fn related_id(value: &str, from: &str, to: &str) -> Option<String> {
    valid_prefixed_ulid(value, from).then(|| format!("{to}{}", &value[from.len()..]))
}

pub fn valid_issue_id(value: &str) -> bool {
    valid_prefixed_ulid(value, "iss_")
}

pub fn valid_task_id(value: &str) -> bool {
    valid_prefixed_ulid(value, "tsk_")
}

pub fn issue_thread_id(issue: &str) -> Option<String> {
    related_id(issue, "iss_", "thr_")
}

pub fn thread_issue_id(thread: &str) -> Option<String> {
    related_id(thread, "thr_", "iss_")
}

pub fn task_thread_id(task: &str) -> Option<String> {
    related_id(task, "tsk_", "thr_")
}

pub fn thread_task_id(thread: &str) -> Option<String> {
    related_id(thread, "thr_", "tsk_")
}

pub fn valid_board_id(value: &str) -> bool {
    valid_prefixed_ulid(value, "brd_")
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
pub enum BoardAction {
    Create { name: String },
    CreateChannel { path: ChannelPath },
    Grant(Grant),
    SetConnectorSync(ConnectorSyncGrant),
    SetConnectorSource(ConnectorSourceChange),
    Revoke { grant_id: String },
    RegisterWatcher(Box<Watcher>),
    RevokeWatcher { id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardCommand {
    pub board_id: String,
    pub action: BoardAction,
}

#[derive(Debug, thiserror::Error)]
pub enum BoardStateError {
    #[error("board state is missing {0}")]
    MissingField(&'static str),
    #[error("board state contains a duplicate {0}")]
    Duplicate(&'static str),
    #[error("connector source entry does not match its workload")]
    MismatchedConnectorSource,
    #[error("board state contains an invalid permission")]
    Permission,
    #[error(transparent)]
    Board(#[from] BoardError),
    #[error(transparent)]
    ExternalChannel(#[from] ExternalChannelError),
    #[error(transparent)]
    ConnectorKey(#[from] ConnectorKeyError),
    #[error("board state contains an invalid watcher target URL")]
    Url(#[from] url::ParseError),
    #[error(transparent)]
    Grant(#[from] GrantWriteError),
}

#[derive(Debug, Clone, Default, PartialEq)]
struct BoardView {
    transfer_permits: BTreeMap<String, v1::TransferPermit>,
    released_transfer_permits: BTreeMap<String, v1::TransferPermit>,
    pending_changes: BTreeMap<u64, v1::AuthorizationChangePending>,
    last_change_id: u64,
    source_admissions: BTreeMap<String, v1::SourceTransferAdmissionRecorded>,
    name: Option<String>,
    channels: BTreeSet<ChannelPath>,
    grants: BTreeMap<String, Grant>,
    grant_bundles: BTreeMap<String, GrantBundle>,
    watchers: BTreeMap<String, Watcher>,
    connector_sync: BTreeMap<ChannelPath, BTreeMap<String, PrincipalId>>,
    connector_sources: BTreeMap<PrincipalId, BTreeMap<ExternalChannel, ConnectorSourceBinding>>,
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

fn board_event(event: impl Into<BoardEventCase>) -> BoardEvent {
    BoardEvent {
        event: Some(event.into()),
    }
}

#[derive(Debug, Clone)]
pub struct Board {
    state: OnceLock<state_v1::BoardStateSnapshot>,
    view: BoardView,
    valid: bool,
}

impl Default for Board {
    fn default() -> Self {
        Self {
            state: OnceLock::new(),
            view: BoardView::default(),
            valid: true,
        }
    }
}

impl PartialEq for Board {
    fn eq(&self, other: &Self) -> bool {
        self.view == other.view
    }
}

impl Eq for Board {}

impl Board {
    fn view(&self) -> Result<&BoardView, BoardStateError> {
        if self.valid {
            return Ok(&self.view);
        }
        match self.state.get() {
            Some(state) => BoardView::try_from(state).map(|_| &self.view),
            None => Err(BoardStateError::MissingField("state")),
        }
    }

    pub fn validate(&self) -> Result<(), BoardStateError> {
        self.view().map(|_| ())
    }

    pub fn name(&self) -> Option<&str> {
        self.view.name.as_deref()
    }

    pub fn channels(&self) -> &BTreeSet<ChannelPath> {
        &self.view.channels
    }

    pub fn watchers(&self) -> &BTreeMap<String, Watcher> {
        &self.view.watchers
    }

    pub fn connector_sync_workload(&self, channel: &ChannelPath, key: &str) -> Option<&PrincipalId> {
        self.view.connector_sync.get(channel)?.get(key)
    }

    pub fn connector_source_channel(
        &self,
        workload: &PrincipalId,
        key: &str,
        external_channel: &str,
    ) -> Option<&ChannelPath> {
        self.view
            .connector_sources
            .get(workload)?
            .get(external_channel)
            .filter(|binding| binding.key() == key)
            .map(ConnectorSourceBinding::channel)
    }

    pub fn connector_sources(&self) -> impl Iterator<Item = &ConnectorSourceBinding> {
        self.view.connector_sources.values().flat_map(BTreeMap::values)
    }

    pub fn grants(&self) -> impl Iterator<Item = &Grant> {
        self.view.grants.values()
    }

    pub fn grant_bundles(&self) -> impl Iterator<Item = &GrantBundle> {
        self.view.grant_bundles.values()
    }

    pub fn grant_bundle(&self, id: &str) -> Option<GrantBundle> {
        self.view.grant_bundle(id)
    }

    pub fn grantees(&self) -> impl Iterator<Item = &Grantee> {
        self.view
            .grants
            .values()
            .map(|grant| &grant.grantee)
            .chain(self.view.grant_bundles.values().flat_map(|grant| &grant.grantees))
    }

    pub fn decide(&self, action: &BoardAction) -> Result<BoardEvent, BoardError> {
        self.view().map_err(|_| BoardError::InvalidState)?.decide(action)
    }

    pub fn apply(&mut self, event: &BoardEvent) -> Result<(), BoardStateError> {
        self.validate()?;
        // Each event validates its inputs before it mutates the view.
        self.view.apply(event)?;
        self.state.take();
        Ok(())
    }

    pub fn admits_to_vercel_everyone(&self, caller: &AccessContext) -> bool {
        self.view.admits_to_vercel_everyone(caller)
    }

    pub fn resolve(&self, caller: &AccessContext, channel: &ChannelPath) -> AccessDecision {
        self.view.resolve(caller, channel)
    }

    pub fn explain(&self, caller: &AccessContext, channel: &ChannelPath) -> GrantExplanation {
        self.view.explain(caller, channel)
    }

    pub fn resolve_board(&self, caller: &AccessContext) -> AccessDecision {
        self.view.resolve_board(caller)
    }

    pub fn access_summary(&self, caller: &AccessContext) -> BTreeMap<String, Permissions> {
        self.view.access_summary(caller)
    }

    pub fn snapshot_state(&self) -> &state_v1::BoardStateSnapshot {
        self.state.get_or_init(|| board_state_to_proto(&self.view))
    }
}

impl Serialize for Board {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.snapshot_state().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Board {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        state_v1::BoardStateSnapshot::deserialize(deserializer).map(Self::from)
    }
}

impl BoardView {
    fn connector_sync_workload(&self, channel: &ChannelPath, key: &str) -> Option<PrincipalId> {
        self.connector_sync.get(channel)?.get(key).cloned()
    }

    fn connector_source_channel(
        &self,
        workload: &PrincipalId,
        key: &str,
        external_channel: &str,
    ) -> Option<ChannelPath> {
        self.connector_sources
            .get(workload)?
            .get(external_channel)
            .filter(|binding| binding.key() == key)
            .map(|binding| binding.channel().clone())
    }

    fn has_grant(&self, id: &str) -> bool {
        self.grants.contains_key(id) || self.grant_bundles.contains_key(id)
    }

    fn grant_bundle(&self, id: &str) -> Option<GrantBundle> {
        self.grant_bundles
            .get(id)
            .cloned()
            .or_else(|| self.grants.get(id).map(GrantBundle::from))
    }

    fn grant_patterns(&self) -> impl Iterator<Item = &ChannelPattern> {
        self.grants
            .values()
            .map(|grant| &grant.pattern)
            .chain(self.grant_bundles.values().flat_map(|grant| grant.can.keys()))
    }

    fn grant_entries(&self) -> impl Iterator<Item = GrantEntry<'_>> {
        let native = self.grants.values().map(|grant| GrantEntry {
            id: &grant.id,
            pattern: &grant.pattern,
            grantee: &grant.grantee,
            can: EntryPermissions::Native(&grant.permissions),
            match_subject_first: false,
        });
        let bundles = self.grant_bundles.values().flat_map(|grant| {
            grant.can.iter().flat_map(move |(pattern, can)| {
                grant.grantees.iter().map(move |grantee| GrantEntry {
                    id: &grant.id,
                    pattern,
                    grantee,
                    can: EntryPermissions::Bundle(can),
                    match_subject_first: grant.match_subject_first,
                })
            })
        });
        native.chain(bundles)
    }

    fn decide(&self, action: &BoardAction) -> Result<BoardEvent, BoardError> {
        match action {
            BoardAction::Create { .. } if self.name.is_some() => Err(BoardError::BoardExists),
            BoardAction::Create { name } if name.trim().is_empty() => Err(BoardError::EmptyName),
            BoardAction::Create { name } => Ok(board_event(v1::Created { name: name.clone() })),
            _ if self.name.is_none() => Err(BoardError::BoardMissing),
            BoardAction::CreateChannel { path } if self.channels.contains(path) => Err(BoardError::ChannelExists),
            BoardAction::CreateChannel { path } => Ok(board_event(v1::ChannelCreated {
                path: channel_path_to_proto(path).into(),
            })),
            BoardAction::Grant(grant) if self.has_grant(&grant.id) => Err(BoardError::GrantExists),
            BoardAction::Grant(grant)
                if grant.id.trim().is_empty()
                    || matches!(&grant.grantee, Grantee::Group(group) if group.trim().is_empty()) =>
            {
                Err(BoardError::EmptyName)
            }
            BoardAction::Grant(grant) => Ok(board_event(v1::Granted {
                grant: grant_to_proto(grant).into(),
            })),
            BoardAction::Revoke { grant_id } if self.has_grant(grant_id) => Ok(board_event(v1::Revoked {
                grant_id: grant_id.clone(),
            })),
            BoardAction::SetConnectorSync(change) => {
                if !self.channels.contains(&change.channel) {
                    return Err(BoardError::ConnectorSyncChannelMissing);
                }
                if !ConnectorSyncGrant::valid_key(&change.key) {
                    return Err(BoardError::InvalidConnectorSyncKey);
                }
                if self
                    .connector_sync_workload(&change.channel, &change.key)
                    .is_some_and(|current| current != change.workload_id)
                {
                    return Err(BoardError::ConnectorSyncConflict);
                }
                Ok(board_event(v1::ConnectorSyncChanged {
                    change: connector_sync_grant_to_proto(change).into(),
                }))
            }
            BoardAction::SetConnectorSource(change) => {
                let binding = change.binding();
                if !self.channels.contains(binding.channel()) {
                    return Err(BoardError::ConnectorSyncChannelMissing);
                }
                if matches!(change, ConnectorSourceChange::Bind(_))
                    && self.connector_sync_workload(binding.channel(), binding.key())
                        != Some(binding.workload_id().clone())
                {
                    return Err(BoardError::ConnectorSourceOptInMissing);
                }
                if self
                    .connector_source_channel(
                        binding.workload_id(),
                        binding.key(),
                        binding.external_channel().as_str(),
                    )
                    .is_some_and(|channel| &channel != binding.channel())
                {
                    return Err(BoardError::ConnectorSourceConflict);
                }
                Ok(board_event(v1::ConnectorSourceChanged {
                    change: connector_source_change_to_proto(change).into(),
                }))
            }
            BoardAction::RegisterWatcher(watcher) => {
                watcher.validate()?;
                if self.watchers.contains_key(&watcher.id) {
                    return Err(WatcherError::Exists.into());
                }
                Ok(board_event(v1::WatcherRegistered {
                    watcher: watcher_to_proto(watcher).into(),
                }))
            }
            BoardAction::RevokeWatcher { id } => {
                if !self.watchers.contains_key(id) {
                    return Err(WatcherError::Missing.into());
                }
                Ok(board_event(v1::WatcherRevoked { id: id.clone() }))
            }
            BoardAction::Revoke { .. } => Err(BoardError::GrantMissing),
        }
    }

    fn apply(&mut self, event: &BoardEvent) -> Result<(), BoardStateError> {
        match event.event.as_ref().ok_or(BoardStateError::MissingField("event"))? {
            BoardEventCase::Created(event) => {
                if event.name.trim().is_empty() {
                    return Err(BoardError::EmptyName.into());
                }
                self.name = Some(event.name.clone());
            }
            BoardEventCase::ChannelCreated(event) => {
                self.channels.insert(
                    event
                        .path
                        .as_option()
                        .ok_or(BoardStateError::MissingField("channel_created.path"))?
                        .try_into()?,
                );
            }
            BoardEventCase::Granted(event) => {
                let grant = Grant::try_from(
                    event
                        .grant
                        .as_option()
                        .ok_or(BoardStateError::MissingField("granted.grant"))?,
                )?;
                if grant.id.trim().is_empty()
                    || matches!(&grant.grantee, Grantee::Group(group) if group.trim().is_empty())
                {
                    return Err(BoardError::EmptyName.into());
                }
                self.grants.insert(grant.id.clone(), grant);
            }
            BoardEventCase::GrantBundleCreated(event) => {
                let grant = GrantBundle::try_from(
                    event
                        .grant
                        .as_option()
                        .ok_or(BoardStateError::MissingField("grant_bundle.grant"))?,
                )?;
                grant.validate()?;
                self.grants.remove(&grant.id);
                self.grant_bundles.insert(grant.id.clone(), grant);
            }
            BoardEventCase::GrantBundleUpdated(event) => {
                let grant = GrantBundle::try_from(
                    event
                        .grant
                        .as_option()
                        .ok_or(BoardStateError::MissingField("grant_bundle.grant"))?,
                )?;
                grant.validate()?;
                self.grants.remove(&grant.id);
                self.grant_bundles.insert(grant.id.clone(), grant);
            }
            BoardEventCase::ConnectorSyncChanged(event) => {
                let change = ConnectorSyncGrant::try_from(
                    event
                        .change
                        .as_option()
                        .ok_or(BoardStateError::MissingField("connector_sync.change"))?,
                )?;
                let channel = change.channel.clone();
                let key = change.key.clone();
                let workload_id = change.workload_id.clone();
                if change.enabled {
                    self.connector_sync
                        .entry(channel.clone())
                        .or_default()
                        .insert(key.clone(), workload_id.clone());
                } else if let Some(keys) = self.connector_sync.get_mut(&channel) {
                    keys.remove(&key);
                    if keys.is_empty() {
                        self.connector_sync.remove(&channel);
                    }
                }
                if !change.enabled
                    && let Some(sources) = self.connector_sources.get_mut(&workload_id)
                {
                    sources.retain(|_, binding| binding.channel() != &channel || binding.key() != key);
                    if sources.is_empty() {
                        self.connector_sources.remove(&workload_id);
                    }
                }
            }
            BoardEventCase::ConnectorSourceChanged(event) => {
                match ConnectorSourceChange::try_from(
                    event
                        .change
                        .as_option()
                        .ok_or(BoardStateError::MissingField("connector_source.change"))?,
                )? {
                    ConnectorSourceChange::Bind(binding) => {
                        self.connector_sources
                            .entry(binding.workload_id().clone())
                            .or_default()
                            .insert(binding.external_channel().clone(), binding);
                    }
                    ConnectorSourceChange::Unbind(binding) => {
                        if let Some(sources) = self.connector_sources.get_mut(binding.workload_id()) {
                            if sources
                                .get(binding.external_channel())
                                .is_some_and(|existing| existing.channel() == binding.channel())
                            {
                                sources.remove(binding.external_channel());
                            }
                            if sources.is_empty() {
                                self.connector_sources.remove(binding.workload_id());
                            }
                        }
                    }
                }
            }
            BoardEventCase::WatcherRegistered(event) => {
                let watcher = Watcher::try_from(
                    event
                        .watcher
                        .as_option()
                        .ok_or(BoardStateError::MissingField("watcher_registered.watcher"))?,
                )?;
                self.watchers.insert(watcher.id.clone(), watcher);
            }
            BoardEventCase::WatcherRevoked(event) => {
                self.watchers.remove(&event.id);
            }
            BoardEventCase::SourceTransferAdmissionRecorded(event) => {
                if self.source_admissions.contains_key(&event.transfer_id) || event.input_digest.len() != 32 {
                    return Err(BoardError::InvalidState.into());
                }
                self.source_admissions.insert(event.transfer_id.clone(), *event.clone());
            }
            BoardEventCase::TransferPermitAcquired(event) => {
                let permit = event
                    .permit
                    .as_option()
                    .ok_or(BoardStateError::MissingField("transfer permit"))?;
                if self.transfer_permits.contains_key(&permit.transfer_id)
                    || self.released_transfer_permits.contains_key(&permit.transfer_id)
                {
                    return Err(BoardStateError::Duplicate("transfer permit"));
                }
                self.transfer_permits.insert(permit.transfer_id.clone(), permit.clone());
            }
            BoardEventCase::TransferPermitReleased(event) => {
                let permit = self
                    .transfer_permits
                    .remove(&event.transfer_id)
                    .ok_or(BoardStateError::MissingField("held transfer permit"))?;
                self.released_transfer_permits.insert(event.transfer_id.clone(), permit);
            }
            BoardEventCase::AuthorizationChangePending(change) => {
                self.enqueue_authorization_change(change)?;
            }
            BoardEventCase::AuthorizationChangeCompleted(change) => {
                let pending = self
                    .pending_changes
                    .first_key_value()
                    .filter(|(id, _)| **id == change.change_id)
                    .ok_or(BoardError::InvalidState)?
                    .1;
                if pending
                    .conflicting_transfers
                    .iter()
                    .any(|id| self.transfer_permits.contains_key(id))
                {
                    return Err(BoardError::InvalidState.into());
                }
                self.pending_changes.remove(&change.change_id);
            }
            BoardEventCase::Revoked(event) => {
                self.grants.remove(&event.grant_id);
                self.grant_bundles.remove(&event.grant_id);
            }
        }
        Ok(())
    }

    fn admits_to_vercel_everyone(&self, caller: &AccessContext) -> bool {
        matches!(caller.principal, Principal::Person(_))
            || self
                .grant_entries()
                .any(|grant| !matches!(grant.grantee, Grantee::Everyone) && grant.grantee.proximity(caller).is_some())
    }

    fn resolve(&self, caller: &AccessContext, channel: &ChannelPath) -> AccessDecision {
        self.resolve_patterns(caller, |pattern| pattern.specificity(channel))
    }

    fn explain(&self, caller: &AccessContext, channel: &ChannelPath) -> GrantExplanation {
        let decision = self.resolve(caller, channel);
        let mut others = BTreeMap::new();
        for grant in self.grant_entries() {
            if Some(grant.pattern) != decision.pattern.as_ref()
                && grant.grantee.proximity(caller).is_some()
                && let Some(rank) = grant.pattern.specificity(channel)
            {
                others.insert(rank, grant.pattern);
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
            over: others.into_values().rev().cloned().collect(),
            level,
            role_limited,
        }
    }

    fn resolve_board(&self, caller: &AccessContext) -> AccessDecision {
        self.resolve_patterns(caller, |pattern| {
            matches!(pattern, ChannelPattern::Everywhere).then_some((0, 0))
        })
    }

    fn access_summary(&self, caller: &AccessContext) -> BTreeMap<String, Permissions> {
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

impl AsRef<state_v1::BoardStateSnapshot> for Board {
    fn as_ref(&self) -> &state_v1::BoardStateSnapshot {
        self.snapshot_state()
    }
}

impl AsRef<Self> for Board {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl From<state_v1::BoardStateSnapshot> for Board {
    fn from(state: state_v1::BoardStateSnapshot) -> Self {
        let view = BoardView::try_from(&state);
        Self {
            state: OnceLock::from(state),
            valid: view.is_ok(),
            view: view.unwrap_or_default(),
        }
    }
}

impl From<BoardView> for Board {
    fn from(view: BoardView) -> Self {
        Self {
            state: OnceLock::new(),
            view,
            valid: true,
        }
    }
}

impl Evolve<BoardEvent> for Board {
    type Error = BoardStateError;

    fn evolve(mut self, event: &BoardEvent) -> Result<Self, Self::Error> {
        self.apply(event)?;
        Ok(self)
    }
}

impl Terminal for Board {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(&self) -> Option<&Self::Outcome> {
        None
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
    fn decide(state: Active<'_, Board>, command: &Self) -> Result<Decision<Self>, BoardError> {
        state.decide(&command.action).map(Decision::event)
    }
}

#[cfg(test)]
mod tests;
