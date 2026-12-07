pub use crate::constants::GRANT_RECIPIENT_LIMIT;
use crate::watcher::{Watcher, WatcherError};
pub use crate::{
    ConnectorKey, ConnectorSourceBinding, ConnectorSourceChange, ExternalChannel,
    board_error::BoardError,
    channel_path::ChannelPath,
    channel_pattern::ChannelPattern,
    github_identity::GithubIdentity,
    permission::{Permission, Permissions},
    principal::Principal,
    principal_id::PrincipalId,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod grant_writes;
pub use grant_writes::{
    GrantBundle, GrantCan, GrantChange, GrantRemoval, GrantRules, GrantScope, GrantWriteError, is_project_id,
    project_workload, project_workload_id,
};
use trogon_decider::{Decider, Decision, Evolve, WritePrecondition};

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
pub enum BoardEvent {
    Created { name: String },
    ChannelCreated { path: ChannelPath },
    Granted(Grant),
    GrantBundleCreated { grant: GrantBundle, at: i64 },
    GrantBundleUpdated { grant: GrantBundle, at: i64 },
    ConnectorSyncChanged(ConnectorSyncGrant),
    ConnectorSourceChanged(ConnectorSourceChange),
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
            Self::ConnectorSourceChanged(_) => "connector.source_changed",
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
                | "connector.source_changed"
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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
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

    pub fn connector_source_channel(
        &self,
        workload: &PrincipalId,
        key: &str,
        external_channel: &str,
    ) -> Option<&ChannelPath> {
        self.connector_sources
            .get(workload)?
            .get(external_channel)
            .filter(|binding| binding.key() == key)
            .map(ConnectorSourceBinding::channel)
    }

    pub fn connector_sources(&self) -> impl Iterator<Item = &ConnectorSourceBinding> {
        self.connector_sources.values().flat_map(BTreeMap::values)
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
            BoardAction::SetConnectorSource(change) => {
                let binding = change.binding();
                if !self.channels.contains(binding.channel()) {
                    return Err(BoardError::ConnectorSyncChannelMissing);
                }
                if matches!(change, ConnectorSourceChange::Bind(_))
                    && self.connector_sync_workload(binding.channel(), binding.key()) != Some(binding.workload_id())
                {
                    return Err(BoardError::ConnectorSourceOptInMissing);
                }
                if self
                    .connector_source_channel(
                        binding.workload_id(),
                        binding.key(),
                        binding.external_channel().as_str(),
                    )
                    .is_some_and(|channel| channel != binding.channel())
                {
                    return Err(BoardError::ConnectorSourceConflict);
                }
                Ok(BoardEvent::ConnectorSourceChanged(change.clone()))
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
                if !change.enabled
                    && let Some(sources) = self.connector_sources.get_mut(&change.workload_id)
                {
                    sources.retain(|_, binding| binding.channel() != &change.channel || binding.key() != change.key);
                    if sources.is_empty() {
                        self.connector_sources.remove(&change.workload_id);
                    }
                }
            }
            BoardEvent::ConnectorSourceChanged(change) => match change {
                ConnectorSourceChange::Bind(binding) => {
                    self.connector_sources
                        .entry(binding.workload_id().clone())
                        .or_default()
                        .insert(binding.external_channel().clone(), binding.clone());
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
            },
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
        trogon_decider_runtime::SnapshotTypeName::new("trogonai.board.v1")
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
mod tests;
