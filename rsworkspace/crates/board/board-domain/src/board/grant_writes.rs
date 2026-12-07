use super::{
    AccessContext, Board, BoardError, BoardEvent, BoardView, ChannelPattern, GithubGrant, Grant, Grantee, Permission,
    Permissions, Principal, PrincipalId, board_event, grant_bundle_to_proto, v1,
};
use crate::constants::GRANT_RECIPIENT_LIMIT;
use Permission::{Label, Manage, Post, React, Read};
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
            Self::All => [Read, Post, React, Label, Manage].into_iter().collect(),
            Self::Explicit(permissions) if permissions.contains(&Manage) => Self::All.effective(),
            Self::Explicit(permissions) => {
                let mut can: Permissions = permissions.iter().copied().collect();
                if can.contains(&React) || can.contains(&Label) {
                    can.insert(Read);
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantRemoval {
    Github {
        selector: Box<GithubGrant>,
        legacy_workload: Option<PrincipalId>,
    },
    Exact(Grantee),
    VercelProject(String),
    VercelProjectGroup(String),
    VercelApp {
        team: String,
        client_id: String,
    },
}

impl GrantRemoval {
    fn matches(&self, grantee: &Grantee) -> bool {
        match (self, grantee) {
            (Self::Exact(target), grantee) => target == grantee,
            (Self::Github { selector, .. }, Grantee::Github(candidate)) => selector.removes(candidate),
            (
                Self::Github {
                    selector,
                    legacy_workload: Some(legacy_workload),
                },
                Grantee::Individual(Principal::Workload(candidate)),
            ) => !selector.is_narrowed() && legacy_workload == candidate,
            (Self::VercelProject(project), Grantee::Individual(Principal::Workload(id))) => {
                project_workload(id.as_str()).is_some_and(|(candidate, _)| candidate == project)
            }
            (Self::VercelProject(project), Grantee::VercelProject { project_id, .. }) => project == project_id,
            (Self::VercelProjectGroup(team), Grantee::VercelProjects { team: candidate, .. }) => team == candidate,
            (
                Self::VercelApp { team, client_id },
                Grantee::VercelApp {
                    team: candidate,
                    client_id: id,
                    ..
                },
            ) => team == candidate && client_id == id,
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub enum GrantChange {
    Create(Vec<GrantBundle>),
    Update {
        id: String,
        add: Vec<Grantee>,
        remove: Vec<GrantRemoval>,
        can: Option<GrantRules>,
    },
    Revoke(String),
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

impl Board {
    pub fn decide_grant_change(
        &self,
        caller: &AccessContext,
        scope: Option<&GrantScope>,
        change: &GrantChange,
        allow_lockout: bool,
        at: i64,
    ) -> Result<Vec<BoardEvent>, GrantWriteError> {
        self.view()
            .map_err(|_| GrantWriteError::InvalidState)?
            .decide_grant_change(caller, scope, change, allow_lockout, at)
    }
}

impl BoardView {
    pub fn decide_grant_change(
        &self,
        caller: &AccessContext,
        scope: Option<&GrantScope>,
        change: &GrantChange,
        allow_lockout: bool,
        at: i64,
    ) -> Result<Vec<BoardEvent>, GrantWriteError> {
        if self.name.is_none() {
            return Err(BoardError::BoardMissing.into());
        }
        let current = |pattern: &ChannelPattern, include_everyone| {
            self.scoped_grant_access(caller, scope, pattern, include_everyone)
        };
        let manages = |pattern: &ChannelPattern, include_everyone| {
            current(pattern, include_everyone).contains(&Permission::Manage)
        };
        let may_list = manages(&ChannelPattern::Everywhere, true);
        let mut touched = BTreeSet::new();
        let mut offered = Vec::new();
        let mut previous = None;
        let events = match change {
            GrantChange::Create(grants) => {
                if !(1..=16).contains(&grants.len()) {
                    return Err(GrantWriteError::Invalid);
                }
                let mut ids = BTreeSet::new();
                let mut events = Vec::new();
                for grant in grants {
                    grant.validate()?;
                    if !ids.insert(&grant.id) || self.has_grant(&grant.id) {
                        return Err(BoardError::GrantExists.into());
                    }
                    touched.extend(grant.can.keys().cloned());
                    offered.push(grant.can.clone());
                    events.push(board_event(v1::GrantBundleCreated {
                        grant: grant_bundle_to_proto(grant).into(),
                        at,
                    }));
                }
                events
            }
            GrantChange::Update { id, add, remove, can } => {
                let mut grant = self.grant_bundle(id).ok_or(if may_list {
                    BoardError::GrantMissing.into()
                } else {
                    GrantWriteError::Denied
                })?;
                self.check_grant_reach(&grant.can.keys().cloned().collect(), scope, &manages)?;
                previous = Some(grant.clone());
                touched.extend(grant.can.keys().cloned());
                for removal in remove {
                    let previous_count = grant.grantees.len();
                    grant.grantees.retain(|member| !removal.matches(member));
                    if grant.grantees.len() == previous_count {
                        return Err(GrantWriteError::NotInGrant);
                    }
                }
                for grantee in add {
                    if !grant.grantees.contains(grantee) {
                        grant.grantees.push(grantee.clone());
                    }
                }
                if grant.grantees.is_empty() {
                    return Err(GrantWriteError::Empty);
                }
                if let Some(can) = can {
                    grant.can = can.clone();
                }
                grant.validate()?;
                touched.extend(grant.can.keys().cloned());
                if !add.is_empty() || can.is_some() {
                    offered.push(grant.can.clone());
                }
                vec![board_event(v1::GrantBundleUpdated {
                    grant: grant_bundle_to_proto(&grant).into(),
                    at,
                })]
            }
            GrantChange::Revoke(id) => {
                let Some(grant) = self.grant_bundle(id) else {
                    return Err(if may_list {
                        GrantWriteError::AlreadyRevoked
                    } else {
                        GrantWriteError::Denied
                    });
                };
                touched.extend(grant.can.keys().cloned());
                previous = Some(grant);
                vec![board_event(v1::Revoked { grant_id: id.clone() })]
            }
        };
        self.check_grant_reach(&touched, scope, &manages)?;
        for permissions in &offered {
            for (pattern, can) in permissions {
                if !can.effective().is_subset(&current(pattern, false))
                    || !can.effective().is_subset(&current(pattern, true))
                {
                    return Err(GrantWriteError::Denied);
                }
            }
        }
        let mut next = self.clone();
        for event in &events {
            next.apply(event).map_err(|_| GrantWriteError::InvalidState)?;
        }
        let spots: BTreeSet<_> = self
            .grant_patterns()
            .chain(next.grant_patterns())
            .chain(scope.into_iter().flat_map(BTreeMap::keys))
            .cloned()
            .collect();
        if !offered.is_empty()
            && spots
                .iter()
                .any(|pattern| !next.everyone_grant_access(pattern).is_subset(&current(pattern, true)))
        {
            return Err(GrantWriteError::Denied);
        }
        if let Some(removed) = previous {
            let replacement = next.grant_bundle(&removed.id);
            for spot in &spots {
                if let Some(former) = self.grant_pattern_at(spot)
                    && removed.can.contains_key(former)
                    && next.exposes_fallback(
                        former,
                        spot,
                        &removed,
                        replacement.as_ref(),
                        &current(spot, false),
                        &current(spot, true),
                    )
                {
                    return Err(GrantWriteError::Denied);
                }
            }
        }
        if !allow_lockout
            && spots.iter().any(|spot| {
                touched.iter().any(|pattern| pattern.covers(spot))
                    && [false, true].into_iter().any(|include_everyone| {
                        manages(spot, include_everyone)
                            && !next
                                .scoped_grant_access(caller, scope, spot, include_everyone)
                                .contains(&Permission::Manage)
                    })
            })
        {
            return Err(GrantWriteError::Lockout);
        }
        Ok(events)
    }

    fn grant_pattern_at(&self, target: &ChannelPattern) -> Option<&ChannelPattern> {
        self.grant_patterns()
            .filter_map(|pattern| pattern.rank_at(target).map(|rank| (pattern, rank)))
            .max_by_key(|(_, rank)| *rank)
            .map(|(pattern, _)| pattern)
    }

    fn exposes_fallback(
        &self,
        former: &ChannelPattern,
        target: &ChannelPattern,
        removed: &GrantBundle,
        replacement: Option<&GrantBundle>,
        own: &Permissions,
        effective: &Permissions,
    ) -> bool {
        let Some(winner) = self.grant_pattern_at(target) else {
            return false;
        };
        let removed = removed.grantees.iter().filter(|grantee| {
            replacement.is_none_or(|replacement| {
                !replacement.can.contains_key(former) || !replacement.grantees.contains(grantee)
            })
        });
        self.grant_entries()
            .filter(|grant| &grant.pattern == winner)
            .any(|grant| {
                let can = grant.permissions();
                if can.is_subset(own) && can.is_subset(effective) {
                    return false;
                }
                if former != winner {
                    return former.rank_at(target) > winner.rank_at(target);
                }
                removed.clone().any(|removed| {
                    may_inherit(removed, &grant.grantee)
                        && !self
                            .grant_entries()
                            .any(|remaining| &remaining.pattern == winner && &remaining.grantee == removed)
                })
            })
    }

    fn check_grant_reach(
        &self,
        touched: &BTreeSet<ChannelPattern>,
        scope: Option<&GrantScope>,
        manages: &impl Fn(&ChannelPattern, bool) -> bool,
    ) -> Result<(), GrantWriteError> {
        let within = self.grant_patterns().chain(scope.into_iter().flat_map(BTreeMap::keys));
        if touched.iter().any(|p| !manages(p, true) || !manages(p, false))
            || within
                .filter(|spot| touched.iter().any(|p| p.covers(spot)))
                .any(|p| !manages(p, false))
        {
            return Err(GrantWriteError::Denied);
        }
        Ok(())
    }

    fn scoped_grant_access(
        &self,
        caller: &AccessContext,
        scope: Option<&GrantScope>,
        target: &ChannelPattern,
        include_everyone: bool,
    ) -> Permissions {
        let mut permissions = self
            .resolve_grants(
                caller,
                |pattern| pattern.rank_at(target),
                |grantee| include_everyone || !matches!(grantee, Grantee::Everyone),
            )
            .permissions;
        if let Some(scope) = scope {
            let limit = scope
                .iter()
                .filter_map(|(pattern, permissions)| pattern.rank_at(target).map(|rank| (rank, permissions)))
                .max_by_key(|(rank, _)| *rank)
                .map(|(_, permissions)| permissions);
            permissions.retain(|permission| limit.is_some_and(|allowed| allowed.contains(permission)));
        }
        permissions
    }

    fn everyone_grant_access(&self, target: &ChannelPattern) -> Permissions {
        let mut closest = None;
        let mut permissions = Permissions::new();
        for grant in self
            .grant_entries()
            .filter(|grant| matches!(grant.grantee, Grantee::Everyone))
        {
            if let Some(rank) = grant.pattern.rank_at(target) {
                if Some(rank) > closest {
                    closest = Some(rank);
                    permissions.clear();
                }
                if Some(rank) == closest {
                    permissions.extend(grant.permissions().iter().copied());
                }
            }
        }
        permissions
    }
}

fn may_inherit(removed: &Grantee, fallback: &Grantee) -> bool {
    match (removed, fallback) {
        (Grantee::Individual(Principal::Person(_)), Grantee::AllPeople)
        | (Grantee::Individual(Principal::Workload(_)), Grantee::AllWorkloads)
        | (Grantee::Individual(_), Grantee::Group(_))
        | (Grantee::Individual(Principal::Workload(_)), Grantee::VercelProjects { .. })
        | (Grantee::VercelProjects { .. } | Grantee::VercelApps { .. }, Grantee::AllWorkloads | Grantee::Group(_))
        | (
            Grantee::Github(_) | Grantee::VercelApp { .. } | Grantee::VercelProject { .. },
            Grantee::AllWorkloads | Grantee::Group(_) | Grantee::VercelApps { .. } | Grantee::VercelProjects { .. },
        )
        | (Grantee::Individual(Principal::Workload(_)), Grantee::VercelApps { .. }) => true,
        (removed, Grantee::Everyone) => !matches!(removed, Grantee::Everyone),
        _ => false,
    }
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
