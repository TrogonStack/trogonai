use super::*;
use crate::event_filter::EventFilter;
use crate::watcher::{Owner, Target};
use v1::__buffa::oneof::channel_pattern::Kind as ChannelPatternKind;
use v1::__buffa::oneof::connector_source_change::Change as ConnectorSourceChangeKind;
use v1::__buffa::oneof::grant_can::Kind as GrantCanKind;
use v1::__buffa::oneof::grantee::Kind as GranteeKind;
use v1::__buffa::oneof::principal::Kind as PrincipalKind;
use v1::__buffa::oneof::target::Target as ProtoTarget;

pub(super) fn channel_path_to_proto(value: &ChannelPath) -> v1::ChannelPath {
    v1::ChannelPath {
        value: value.as_str().to_owned(),
    }
}

pub(super) fn channel_pattern_to_proto(value: &ChannelPattern) -> v1::ChannelPattern {
    let kind = match value {
        ChannelPattern::Everywhere => v1::__buffa::oneof::channel_pattern::Kind::Everywhere(Box::default()),
        ChannelPattern::Subtree(path) => {
            v1::__buffa::oneof::channel_pattern::Kind::Subtree(Box::new(channel_path_to_proto(path)))
        }
        ChannelPattern::Exact(path) => {
            v1::__buffa::oneof::channel_pattern::Kind::Exact(Box::new(channel_path_to_proto(path)))
        }
    };
    v1::ChannelPattern { kind: Some(kind) }
}

pub(super) fn principal_id_to_proto(value: &PrincipalId) -> v1::PrincipalId {
    v1::PrincipalId {
        value: value.as_str().to_owned(),
    }
}

pub(super) fn principal_to_proto(value: &Principal) -> v1::Principal {
    let kind = match value {
        Principal::Person(id) => v1::__buffa::oneof::principal::Kind::Person(Box::new(principal_id_to_proto(id))),
        Principal::Workload(id) => v1::__buffa::oneof::principal::Kind::Workload(Box::new(principal_id_to_proto(id))),
    };
    v1::Principal { kind: Some(kind) }
}

fn github_identity_to_proto(value: &GithubIdentity) -> v1::GithubIdentity {
    v1::GithubIdentity {
        repository: value.repository.clone(),
        repository_id: value.repository_id.clone(),
        workflow_ref: value.workflow_ref.clone(),
        git_ref: value.git_ref.clone(),
        event: value.event.clone(),
    }
}

fn github_grant_to_proto(value: &GithubGrant) -> v1::GithubGrant {
    v1::GithubGrant {
        repository: value.repository.clone(),
        repository_id: value.repository_id.clone(),
        workflow: value.workflow.clone(),
        branch: value.branch.clone(),
        event: value.event.clone(),
    }
}

fn permission_to_proto(value: Permission) -> v1::Permission {
    match value {
        Permission::Read => v1::Permission::Read,
        Permission::Post => v1::Permission::Post,
        Permission::Label => v1::Permission::Label,
        Permission::Manage => v1::Permission::Manage,
        Permission::React => v1::Permission::React,
    }
}

fn permissions_to_proto(value: &Permissions) -> v1::Permissions {
    v1::Permissions {
        permissions: value.iter().copied().map(permission_to_proto).map(Into::into).collect(),
    }
}

fn permission_vec_to_proto(value: &[Permission]) -> v1::Permissions {
    v1::Permissions {
        permissions: value.iter().copied().map(permission_to_proto).map(Into::into).collect(),
    }
}

pub(super) fn grantee_to_proto(value: &Grantee) -> v1::Grantee {
    let kind = match value {
        Grantee::Individual(principal) => GranteeKind::Individual(Box::new(principal_to_proto(principal))),
        Grantee::Github(grant) => GranteeKind::Github(Box::new(github_grant_to_proto(grant))),
        Grantee::Group(group) => GranteeKind::Group(group.clone()),
        Grantee::AllPeople => GranteeKind::AllPeople(Box::default()),
        Grantee::AllWorkloads => GranteeKind::AllWorkloads(Box::default()),
        Grantee::VercelProject {
            project_id,
            name,
            team,
            environment,
            principal,
        } => GranteeKind::VercelProject(Box::new(v1::grantee::VercelProject {
            project_id: project_id.clone(),
            name: name.clone(),
            team: team.clone(),
            environment: environment.clone(),
            principal: principal_to_proto(principal).into(),
        })),
        Grantee::VercelProjects { team, environment } => {
            GranteeKind::VercelProjects(Box::new(v1::grantee::VercelProjects {
                team: team.clone(),
                environment: environment.clone(),
            }))
        }
        Grantee::VercelApp {
            team,
            client_id,
            name,
            principal,
        } => GranteeKind::VercelApp(Box::new(v1::grantee::VercelApp {
            team: team.clone(),
            client_id: client_id.clone(),
            name: name.clone(),
            principal: principal_to_proto(principal).into(),
        })),
        Grantee::VercelApps { team } => {
            GranteeKind::VercelApps(Box::new(v1::grantee::VercelApps { team: team.clone() }))
        }
        Grantee::Everyone => GranteeKind::Everyone(Box::default()),
    };
    v1::Grantee { kind: Some(kind) }
}

pub(super) fn grant_to_proto(value: &Grant) -> v1::Grant {
    v1::Grant {
        id: value.id.clone(),
        pattern: channel_pattern_to_proto(&value.pattern).into(),
        grantee: grantee_to_proto(&value.grantee).into(),
        permissions: permissions_to_proto(&value.permissions).into(),
    }
}

fn grant_can_to_proto(value: &GrantCan) -> v1::GrantCan {
    let kind = match value {
        GrantCan::All => GrantCanKind::All(Box::default()),
        GrantCan::Explicit(permissions) => GrantCanKind::Explicit(Box::new(permission_vec_to_proto(permissions))),
        GrantCan::Native(permissions) => GrantCanKind::Native(Box::new(permissions_to_proto(permissions))),
    };
    v1::GrantCan { kind: Some(kind) }
}

pub(super) fn grant_bundle_to_proto(value: &GrantBundle) -> v1::GrantBundle {
    v1::GrantBundle {
        id: value.id.clone(),
        grantees: value.grantees.iter().map(grantee_to_proto).collect(),
        can: value
            .can
            .iter()
            .map(|(pattern, can)| v1::GrantRule {
                pattern: channel_pattern_to_proto(pattern).into(),
                can: grant_can_to_proto(can).into(),
            })
            .collect(),
        match_subject_first: value.match_subject_first,
    }
}

pub(super) fn connector_sync_grant_to_proto(value: &ConnectorSyncGrant) -> v1::ConnectorSyncGrant {
    v1::ConnectorSyncGrant {
        channel: channel_path_to_proto(&value.channel).into(),
        workload_id: principal_id_to_proto(&value.workload_id).into(),
        key: value.key.clone(),
        enabled: value.enabled,
    }
}

fn connector_source_binding_to_proto(value: &ConnectorSourceBinding) -> v1::ConnectorSourceBinding {
    v1::ConnectorSourceBinding {
        channel: channel_path_to_proto(value.channel()).into(),
        workload_id: principal_id_to_proto(value.workload_id()).into(),
        external_channel: v1::ExternalChannel {
            value: value.external_channel().as_str().to_owned(),
        }
        .into(),
    }
}

pub(super) fn connector_source_change_to_proto(value: &ConnectorSourceChange) -> v1::ConnectorSourceChange {
    let change = match value {
        ConnectorSourceChange::Bind(binding) => {
            ConnectorSourceChangeKind::Bind(Box::new(connector_source_binding_to_proto(binding)))
        }
        ConnectorSourceChange::Unbind(binding) => {
            ConnectorSourceChangeKind::Unbind(Box::new(connector_source_binding_to_proto(binding)))
        }
    };
    v1::ConnectorSourceChange { change: Some(change) }
}

fn event_filter_to_proto(value: &EventFilter) -> v1::EventFilter {
    v1::EventFilter {
        channel: value.channel.as_ref().map(channel_pattern_to_proto).into(),
        thread: value.thread.clone(),
        labels: value
            .labels
            .iter()
            .map(|(key, value)| v1::event_filter::Label {
                key: key.clone(),
                value: Some(value.clone()),
            })
            .collect(),
        mention: value.mention.clone(),
        author: value.author.clone(),
        text: value.text.clone(),
        kinds: value.kinds.iter().cloned().collect(),
        task_states: value.task_states.iter().cloned().collect(),
        include_bookkeeping: value.include_bookkeeping,
    }
}

pub(crate) fn owner_to_proto(value: &Owner) -> v1::Owner {
    v1::Owner {
        principal: principal_to_proto(&value.principal).into(),
        github: value.github.as_deref().map(github_identity_to_proto).into(),
        profile: value.profile.clone(),
        delegated_cap: value.delegated_cap.as_ref().map(permissions_to_proto).into(),
        delegated_until: value.delegated_until,
    }
}

impl From<&Owner> for v1::Owner {
    fn from(value: &Owner) -> Self {
        owner_to_proto(value)
    }
}

impl From<&ChannelPath> for v1::ChannelPath {
    fn from(value: &ChannelPath) -> Self {
        channel_path_to_proto(value)
    }
}

fn target_to_proto(value: &Target) -> v1::Target {
    let target = match value {
        Target::Nats(subject) => ProtoTarget::Nats(subject.clone()),
        Target::Http(url) => ProtoTarget::Http(url.to_string()),
    };
    v1::Target { target: Some(target) }
}

pub(super) fn watcher_to_proto(value: &Watcher) -> v1::Watcher {
    v1::Watcher {
        id: value.id.clone(),
        filter: event_filter_to_proto(&value.filter).into(),
        target: target_to_proto(&value.target).into(),
        owner: owner_to_proto(&value.owner).into(),
    }
}

fn required<'a, T>(value: Option<&'a T>, field: &'static str) -> Result<&'a T, BoardStateError> {
    value.ok_or(BoardStateError::MissingField(field))
}

impl TryFrom<&v1::ChannelPath> for ChannelPath {
    type Error = BoardStateError;

    fn try_from(value: &v1::ChannelPath) -> Result<Self, Self::Error> {
        Ok(value.value.clone().try_into()?)
    }
}

impl TryFrom<&v1::PrincipalId> for PrincipalId {
    type Error = BoardStateError;

    fn try_from(value: &v1::PrincipalId) -> Result<Self, Self::Error> {
        Ok(value.value.clone().try_into()?)
    }
}

impl TryFrom<&v1::Principal> for Principal {
    type Error = BoardStateError;

    fn try_from(value: &v1::Principal) -> Result<Self, Self::Error> {
        match required(value.kind.as_ref(), "principal.kind")? {
            PrincipalKind::Person(id) => Ok(Self::Person(id.as_ref().try_into()?)),
            PrincipalKind::Workload(id) => Ok(Self::Workload(id.as_ref().try_into()?)),
        }
    }
}

impl TryFrom<&v1::ChannelPattern> for ChannelPattern {
    type Error = BoardStateError;

    fn try_from(value: &v1::ChannelPattern) -> Result<Self, Self::Error> {
        match required(value.kind.as_ref(), "channel_pattern.kind")? {
            ChannelPatternKind::Everywhere(_) => Ok(Self::Everywhere),
            ChannelPatternKind::Subtree(path) => Ok(Self::Subtree(path.as_ref().try_into()?)),
            ChannelPatternKind::Exact(path) => Ok(Self::Exact(path.as_ref().try_into()?)),
        }
    }
}

impl TryFrom<&v1::GithubIdentity> for GithubIdentity {
    type Error = BoardStateError;

    fn try_from(value: &v1::GithubIdentity) -> Result<Self, Self::Error> {
        Ok(Self {
            repository: value.repository.clone(),
            repository_id: value.repository_id.clone(),
            workflow_ref: value.workflow_ref.clone(),
            git_ref: value.git_ref.clone(),
            event: value.event.clone(),
        })
    }
}

impl TryFrom<&v1::GithubGrant> for GithubGrant {
    type Error = BoardStateError;

    fn try_from(value: &v1::GithubGrant) -> Result<Self, Self::Error> {
        Ok(Self {
            repository: value.repository.clone(),
            repository_id: value.repository_id.clone(),
            workflow: value.workflow.clone(),
            branch: value.branch.clone(),
            event: value.event.clone(),
        })
    }
}

fn permission_from_proto(value: &buffa::EnumValue<v1::Permission>) -> Result<Permission, BoardStateError> {
    match value.as_known() {
        Some(v1::Permission::Read) => Ok(Permission::Read),
        Some(v1::Permission::Post) => Ok(Permission::Post),
        Some(v1::Permission::Label) => Ok(Permission::Label),
        Some(v1::Permission::Manage) => Ok(Permission::Manage),
        Some(v1::Permission::React) => Ok(Permission::React),
        _ => Err(BoardStateError::Permission),
    }
}

fn permissions_from_proto(value: &v1::Permissions) -> Result<Permissions, BoardStateError> {
    value.permissions.iter().map(permission_from_proto).collect()
}

fn permission_vec_from_proto(value: &v1::Permissions) -> Result<Vec<Permission>, BoardStateError> {
    value.permissions.iter().map(permission_from_proto).collect()
}

impl TryFrom<&v1::Grantee> for Grantee {
    type Error = BoardStateError;

    fn try_from(value: &v1::Grantee) -> Result<Self, Self::Error> {
        match required(value.kind.as_ref(), "grantee.kind")? {
            GranteeKind::Individual(principal) => Ok(Self::Individual(principal.as_ref().try_into()?)),
            GranteeKind::Github(grant) => Ok(Self::Github(Box::new(grant.as_ref().try_into()?))),
            GranteeKind::Group(group) => Ok(Self::Group(group.clone())),
            GranteeKind::AllPeople(_) => Ok(Self::AllPeople),
            GranteeKind::AllWorkloads(_) => Ok(Self::AllWorkloads),
            GranteeKind::VercelProject(project) => Ok(Self::VercelProject {
                project_id: project.project_id.clone(),
                name: project.name.clone(),
                team: project.team.clone(),
                environment: project.environment.clone(),
                principal: project
                    .principal
                    .as_option()
                    .ok_or(BoardStateError::MissingField("vercel_project.principal"))?
                    .try_into()?,
            }),
            GranteeKind::VercelProjects(projects) => Ok(Self::VercelProjects {
                team: projects.team.clone(),
                environment: projects.environment.clone(),
            }),
            GranteeKind::VercelApp(app) => Ok(Self::VercelApp {
                team: app.team.clone(),
                client_id: app.client_id.clone(),
                name: app.name.clone(),
                principal: app
                    .principal
                    .as_option()
                    .ok_or(BoardStateError::MissingField("vercel_app.principal"))?
                    .try_into()?,
            }),
            GranteeKind::VercelApps(apps) => Ok(Self::VercelApps {
                team: apps.team.clone(),
            }),
            GranteeKind::Everyone(_) => Ok(Self::Everyone),
        }
    }
}

impl TryFrom<&v1::Grant> for Grant {
    type Error = BoardStateError;

    fn try_from(value: &v1::Grant) -> Result<Self, Self::Error> {
        let grant = Self {
            id: value.id.clone(),
            pattern: value
                .pattern
                .as_option()
                .ok_or(BoardStateError::MissingField("grant.pattern"))?
                .try_into()?,
            grantee: value
                .grantee
                .as_option()
                .ok_or(BoardStateError::MissingField("grant.grantee"))?
                .try_into()?,
            permissions: permissions_from_proto(
                value
                    .permissions
                    .as_option()
                    .ok_or(BoardStateError::MissingField("grant.permissions"))?,
            )?,
        };
        if grant.id.trim().is_empty() || matches!(&grant.grantee, Grantee::Group(group) if group.trim().is_empty()) {
            return Err(BoardError::EmptyName.into());
        }
        Ok(grant)
    }
}

impl TryFrom<&v1::GrantCan> for GrantCan {
    type Error = BoardStateError;

    fn try_from(value: &v1::GrantCan) -> Result<Self, Self::Error> {
        match required(value.kind.as_ref(), "grant_can.kind")? {
            GrantCanKind::All(_) => Ok(Self::All),
            GrantCanKind::Explicit(permissions) => Ok(Self::Explicit(permission_vec_from_proto(permissions)?)),
            GrantCanKind::Native(permissions) => Ok(Self::Native(permissions_from_proto(permissions)?)),
        }
    }
}

impl TryFrom<&v1::GrantBundle> for GrantBundle {
    type Error = BoardStateError;

    fn try_from(value: &v1::GrantBundle) -> Result<Self, Self::Error> {
        let mut can = BTreeMap::new();
        for rule in &value.can {
            let pattern = rule
                .pattern
                .as_option()
                .ok_or(BoardStateError::MissingField("grant_rule.pattern"))?
                .try_into()?;
            let permissions = GrantCan::try_from(
                rule.can
                    .as_option()
                    .ok_or(BoardStateError::MissingField("grant_rule.can"))?,
            )?;
            can.insert(pattern, permissions);
        }
        Ok(Self {
            id: value.id.clone(),
            grantees: value.grantees.iter().map(Grantee::try_from).collect::<Result<_, _>>()?,
            can,
            match_subject_first: value.match_subject_first,
        })
    }
}

impl TryFrom<&v1::ConnectorSyncGrant> for ConnectorSyncGrant {
    type Error = BoardStateError;

    fn try_from(value: &v1::ConnectorSyncGrant) -> Result<Self, Self::Error> {
        let change = Self {
            channel: value
                .channel
                .as_option()
                .ok_or(BoardStateError::MissingField("connector_sync.channel"))?
                .try_into()?,
            workload_id: value
                .workload_id
                .as_option()
                .ok_or(BoardStateError::MissingField("connector_sync.workload_id"))?
                .try_into()?,
            key: value.key.clone(),
            enabled: value.enabled,
        };
        if !Self::valid_key(&change.key) {
            return Err(BoardError::InvalidConnectorSyncKey.into());
        }
        Ok(change)
    }
}

impl TryFrom<&v1::ConnectorSourceBinding> for ConnectorSourceBinding {
    type Error = BoardStateError;

    fn try_from(value: &v1::ConnectorSourceBinding) -> Result<Self, Self::Error> {
        Ok(Self::new(
            value
                .channel
                .as_option()
                .ok_or(BoardStateError::MissingField("connector_source.channel"))?
                .try_into()?,
            value
                .workload_id
                .as_option()
                .ok_or(BoardStateError::MissingField("connector_source.workload_id"))?
                .try_into()?,
            value
                .external_channel
                .as_option()
                .ok_or(BoardStateError::MissingField("connector_source.external_channel"))?
                .value
                .clone()
                .try_into()?,
        ))
    }
}

impl TryFrom<&v1::ConnectorSourceChange> for ConnectorSourceChange {
    type Error = BoardStateError;

    fn try_from(value: &v1::ConnectorSourceChange) -> Result<Self, Self::Error> {
        match required(value.change.as_ref(), "connector_source_change.change")? {
            ConnectorSourceChangeKind::Bind(binding) => Ok(Self::Bind(binding.as_ref().try_into()?)),
            ConnectorSourceChangeKind::Unbind(binding) => Ok(Self::Unbind(binding.as_ref().try_into()?)),
        }
    }
}

impl TryFrom<&v1::EventFilter> for EventFilter {
    type Error = BoardStateError;

    fn try_from(value: &v1::EventFilter) -> Result<Self, Self::Error> {
        let mut labels = BTreeMap::new();
        for label in &value.labels {
            labels.insert(
                label.key.clone(),
                label
                    .value
                    .clone()
                    .ok_or(BoardStateError::MissingField("event_filter.label.value"))?,
            );
        }
        Ok(Self {
            channel: value.channel.as_option().map(ChannelPattern::try_from).transpose()?,
            thread: value.thread.clone(),
            labels,
            mention: value.mention.clone(),
            author: value.author.clone(),
            text: value.text.clone(),
            kinds: value.kinds.iter().cloned().collect(),
            task_states: value.task_states.iter().cloned().collect(),
            include_bookkeeping: value.include_bookkeeping,
        })
    }
}

impl TryFrom<&v1::Owner> for Owner {
    type Error = BoardStateError;

    fn try_from(value: &v1::Owner) -> Result<Self, Self::Error> {
        Ok(Self {
            principal: value
                .principal
                .as_option()
                .ok_or(BoardStateError::MissingField("owner.principal"))?
                .try_into()?,
            github: value
                .github
                .as_option()
                .map(GithubIdentity::try_from)
                .transpose()?
                .map(Box::new),
            profile: value.profile.clone(),
            delegated_cap: value
                .delegated_cap
                .as_option()
                .map(permissions_from_proto)
                .transpose()?,
            delegated_until: value.delegated_until,
        })
    }
}

impl TryFrom<&v1::Target> for Target {
    type Error = BoardStateError;

    fn try_from(value: &v1::Target) -> Result<Self, Self::Error> {
        match required(value.target.as_ref(), "target.target")? {
            ProtoTarget::Nats(subject) => Ok(Self::Nats(subject.clone())),
            ProtoTarget::Http(url) => Ok(Self::Http(url::Url::parse(url)?)),
        }
    }
}

impl TryFrom<&v1::Watcher> for Watcher {
    type Error = BoardStateError;

    fn try_from(value: &v1::Watcher) -> Result<Self, Self::Error> {
        let watcher = Self {
            id: value.id.clone(),
            filter: value
                .filter
                .as_option()
                .ok_or(BoardStateError::MissingField("watcher.filter"))?
                .try_into()?,
            target: value
                .target
                .as_option()
                .ok_or(BoardStateError::MissingField("watcher.target"))?
                .try_into()?,
            owner: value
                .owner
                .as_option()
                .ok_or(BoardStateError::MissingField("watcher.owner"))?
                .try_into()?,
        };
        watcher.validate().map_err(BoardError::from)?;
        Ok(watcher)
    }
}

fn connector_sync_from_proto(
    value: &state_v1::ConnectorSyncEntry,
) -> Result<(ChannelPath, BTreeMap<String, PrincipalId>), BoardStateError> {
    let channel = value
        .channel
        .as_option()
        .ok_or(BoardStateError::MissingField("connector_sync.channel"))?
        .try_into()?;
    let mut bindings = BTreeMap::new();
    for binding in &value.bindings {
        if !ConnectorSyncGrant::valid_key(&binding.key) {
            return Err(BoardError::InvalidConnectorSyncKey.into());
        }
        let workload = binding
            .workload_id
            .as_option()
            .ok_or(BoardStateError::MissingField("connector_sync.workload_id"))?
            .try_into()?;
        if bindings.insert(binding.key.clone(), workload).is_some() {
            return Err(BoardStateError::Duplicate("connector sync binding"));
        }
    }
    Ok((channel, bindings))
}

fn connector_sources_from_proto(
    value: &state_v1::ConnectorSourceEntry,
) -> Result<(PrincipalId, BTreeMap<ExternalChannel, ConnectorSourceBinding>), BoardStateError> {
    let workload = value
        .workload_id
        .as_option()
        .ok_or(BoardStateError::MissingField("connector_source.workload_id"))?
        .try_into()?;
    let mut bindings = BTreeMap::new();
    for binding in &value.bindings {
        let binding = ConnectorSourceBinding::try_from(binding)?;
        if binding.workload_id() != &workload {
            return Err(BoardStateError::MismatchedConnectorSource);
        }
        if bindings.insert(binding.external_channel().clone(), binding).is_some() {
            return Err(BoardStateError::Duplicate("connector source binding"));
        }
    }
    Ok((workload, bindings))
}

impl TryFrom<&state_v1::BoardStateSnapshot> for BoardView {
    type Error = BoardStateError;

    fn try_from(value: &state_v1::BoardStateSnapshot) -> Result<Self, Self::Error> {
        let mut view = Self {
            name: value.name.clone(),
            ..Self::default()
        };
        for permit in &value.transfer_permits {
            if view
                .transfer_permits
                .insert(permit.transfer_id.clone(), permit.try_into()?)
                .is_some()
            {
                return Err(BoardStateError::Duplicate("transfer permit"));
            }
        }
        for permit in &value.released_transfer_permits {
            if view.transfer_permits.contains_key(&permit.transfer_id)
                || view
                    .released_transfer_permits
                    .insert(permit.transfer_id.clone(), permit.clone())
                    .is_some()
            {
                return Err(BoardStateError::Duplicate("released transfer permit"));
            }
        }
        for admission in &value.source_admissions {
            if admission.input_digest.len() != 32 {
                return Err(BoardStateError::InvalidAdmissionDigest);
            }
            if view
                .source_admissions
                .insert(admission.transfer_id.clone(), admission.clone())
                .is_some()
            {
                return Err(BoardStateError::Duplicate("source transfer admission"));
            }
        }
        view.last_change_id = value.last_change_id;
        for pending in &value.pending_changes {
            if pending.change_id > view.last_change_id
                || view
                    .pending_changes
                    .insert(pending.change_id, pending.try_into()?)
                    .is_some()
            {
                return Err(BoardStateError::Duplicate("pending authorization change"));
            }
        }
        for channel in &value.channels {
            if !view.channels.insert(channel.try_into()?) {
                return Err(BoardStateError::Duplicate("channel"));
            }
        }
        for entry in &value.grants {
            let grant = Grant::try_from(
                entry
                    .grant
                    .as_option()
                    .ok_or(BoardStateError::MissingField("grant_entry.grant"))?,
            )?;
            if entry.id != grant.id || view.grants.insert(entry.id.clone(), grant).is_some() {
                return Err(BoardStateError::Duplicate("grant"));
            }
        }
        for entry in &value.grant_bundles {
            let grant = GrantBundle::try_from(
                entry
                    .grant
                    .as_option()
                    .ok_or(BoardStateError::MissingField("grant_bundle_entry.grant"))?,
            )?;
            grant.validate()?;
            if entry.id != grant.id || view.grant_bundles.insert(entry.id.clone(), grant).is_some() {
                return Err(BoardStateError::Duplicate("grant bundle"));
            }
        }
        for entry in &value.watchers {
            let watcher = Watcher::try_from(
                entry
                    .watcher
                    .as_option()
                    .ok_or(BoardStateError::MissingField("watcher_entry.watcher"))?,
            )?;
            if entry.id != watcher.id || view.watchers.insert(entry.id.clone(), watcher).is_some() {
                return Err(BoardStateError::Duplicate("watcher"));
            }
        }
        for entry in &value.connector_sync {
            let (channel, bindings) = connector_sync_from_proto(entry)?;
            if !view.channels.contains(&channel) {
                return Err(BoardError::ConnectorSyncChannelMissing.into());
            }
            if view.connector_sync.insert(channel, bindings).is_some() {
                return Err(BoardStateError::Duplicate("connector sync"));
            }
        }
        for entry in &value.connector_sources {
            let (workload, bindings) = connector_sources_from_proto(entry)?;
            for binding in bindings.values() {
                view.require_connector_opt_in(binding)?;
            }
            if view.connector_sources.insert(workload, bindings).is_some() {
                return Err(BoardStateError::Duplicate("connector source"));
            }
        }
        if view.name.as_ref().is_some_and(|name| name.trim().is_empty()) {
            return Err(BoardError::EmptyName.into());
        }
        Ok(view)
    }
}

pub(super) fn board_state_to_proto(value: &BoardView) -> state_v1::BoardStateSnapshot {
    state_v1::BoardStateSnapshot {
        name: value.name.clone(),
        released_transfer_permits: value.released_transfer_permits.values().cloned().collect(),
        transfer_permits: value
            .transfer_permits
            .values()
            .map(|permit| permit.raw.clone())
            .collect(),
        last_change_id: value.last_change_id,
        source_admissions: value.source_admissions.values().cloned().collect(),
        pending_changes: value
            .pending_changes
            .values()
            .map(|pending| pending.raw.clone())
            .collect(),
        channels: value.channels.iter().map(channel_path_to_proto).collect(),
        grants: value
            .grants
            .iter()
            .map(|(id, grant)| state_v1::GrantEntry {
                id: id.clone(),
                grant: grant_to_proto(grant).into(),
            })
            .collect(),
        grant_bundles: value
            .grant_bundles
            .iter()
            .map(|(id, grant)| state_v1::GrantBundleEntry {
                id: id.clone(),
                grant: grant_bundle_to_proto(grant).into(),
            })
            .collect(),
        watchers: value
            .watchers
            .iter()
            .map(|(id, watcher)| state_v1::WatcherEntry {
                id: id.clone(),
                watcher: watcher_to_proto(watcher).into(),
            })
            .collect(),
        connector_sync: value
            .connector_sync
            .iter()
            .filter(|(_, bindings)| !bindings.is_empty())
            .map(|(channel, bindings)| state_v1::ConnectorSyncEntry {
                channel: channel_path_to_proto(channel).into(),
                bindings: bindings
                    .iter()
                    .map(|(key, workload)| v1::ConnectorSyncBinding {
                        key: key.clone(),
                        workload_id: principal_id_to_proto(workload).into(),
                    })
                    .collect(),
            })
            .collect(),
        connector_sources: value
            .connector_sources
            .iter()
            .filter(|(_, bindings)| !bindings.is_empty())
            .map(|(workload, bindings)| state_v1::ConnectorSourceEntry {
                workload_id: principal_id_to_proto(workload).into(),
                bindings: bindings.values().map(connector_source_binding_to_proto).collect(),
            })
            .collect(),
    }
}

impl From<&AccessContext> for v1::PermitCaller {
    fn from(value: &AccessContext) -> Self {
        Self {
            principal: principal_to_proto(&value.principal).into(),
            github: value.github.as_deref().map(github_identity_to_proto).into(),
            groups: value.groups.iter().cloned().collect(),
            role_cap: permissions_to_proto(&value.role_cap).into(),
            delegated_cap: value.delegated_cap.as_ref().map(permissions_to_proto).into(),
        }
    }
}

impl TryFrom<&v1::PermitCaller> for AccessContext {
    type Error = BoardStateError;
    fn try_from(value: &v1::PermitCaller) -> Result<Self, Self::Error> {
        Ok(Self {
            principal: value
                .principal
                .as_option()
                .ok_or(BoardStateError::MissingField("permit principal"))?
                .try_into()?,
            github: value
                .github
                .as_option()
                .map(GithubIdentity::try_from)
                .transpose()?
                .map(Box::new),
            groups: value.groups.iter().cloned().collect(),
            role_cap: permissions_from_proto(
                value
                    .role_cap
                    .as_option()
                    .ok_or(BoardStateError::MissingField("permit role cap"))?,
            )?,
            delegated_cap: value
                .delegated_cap
                .as_option()
                .map(permissions_from_proto)
                .transpose()?,
        })
    }
}
