use crate::constants::WORKFLOW_REPOSITORY_HEADER;
use anyhow::Result;
use board_domain::board::{AccessContext, Board, BoardError, ChannelPath, Permission, Principal};
use trogon_decider_runtime::Headers;

/// Server-side result of identity verification and a tenant membership lookup.
/// A profile selector must already have passed delegation verification.
#[derive(Clone, Debug)]
pub struct Caller {
    /// Verified credential expiry. Only delegated handles limit durable operations to this deadline.
    pub credential_until: Option<u64>,
    pub access: AccessContext,
    pub can_create_board: bool,
    pub profile: Option<String>,
    pub profile_details: Option<board_domain::thread::ActorProfile>,
}

impl Caller {
    pub fn manages_connector_sync(&self, board: &Board, channel: &ChannelPath) -> bool {
        matches!(self.access.principal, Principal::Person(_))
            && self.profile.is_none()
            && self.access.delegated_cap.is_none()
            && board
                .resolve_board(&self.access)
                .permissions
                .contains(&Permission::Manage)
            && board
                .resolve(&self.access, channel)
                .permissions
                .contains(&Permission::Manage)
    }

    pub fn can_sync(&self, board: &Board, channel: &ChannelPath, key: &str) -> bool {
        let Principal::Workload(workload) = &self.access.principal else {
            return false;
        };
        self.profile.is_none()
            && self.access.delegated_cap.is_none()
            && board.connector_sync_workload(channel, key) == Some(workload)
            && board.resolve(&self.access, channel).allows_reply()
    }

    pub fn owner(&self) -> board_domain::watcher::Owner {
        board_domain::watcher::Owner {
            principal: self.access.principal.clone(),
            github: self.access.github.clone(),
            profile: self.profile.clone(),
            delegated_cap: self.access.delegated_cap.clone(),
            delegated_until: self.access.delegated_cap.as_ref().and(self.credential_until),
        }
    }
    pub fn credential_expires_at(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        let seconds = self.credential_until?.try_into().ok()?;
        chrono::DateTime::from_timestamp(seconds, 0)
    }

    pub fn actor(&self) -> String {
        actor_id(&self.access.principal, self.profile.as_deref())
    }

    pub fn workflow_repository_id(&self) -> Option<&str> {
        match &self.access.principal {
            Principal::Workload(_) => self
                .access
                .github
                .as_deref()
                .map(|identity| identity.repository_id.as_str()),
            Principal::Person(_) => None,
        }
    }

    pub(crate) fn actor_headers(&self) -> Result<Headers> {
        let actor = self.actor();
        let repository = self.workflow_repository_id().map(|id| (WORKFLOW_REPOSITORY_HEADER, id));
        Ok(Headers::from_entries(
            [("actor", actor.as_str())].into_iter().chain(repository),
        )?)
    }

    pub fn actor_profile(&self) -> Option<board_domain::thread::ActorProfile> {
        match self.access.github.as_deref() {
            Some(identity) => Some(board_domain::thread::ActorProfile::with_workflow(
                self.profile_details.as_ref(),
                &identity.repository,
                &identity.repository_id,
            )),
            None => self.profile_details.clone(),
        }
    }

    pub fn authored_message(&self, author: &str) -> bool {
        let actor = self.actor();
        author == actor
            || (self.profile.is_none() && author.split_once('+').is_some_and(|(principal, _)| principal == actor))
    }
}

/// The profile an actor id names, as [`actor_id`] wrote it.
pub fn actor_profile_name(actor: &str) -> Option<&str> {
    actor.split_once('+').map(|(_, profile)| profile)
}

pub fn actor_id(principal: &Principal, profile: Option<&str>) -> String {
    let principal: String = match principal {
        Principal::Person(id) | Principal::Workload(id) => id.clone().into(),
    };
    let principal = principal.replace('%', "%25").replace('+', "%2B");
    match profile {
        Some(profile) => format!("{principal}+{profile}"),
        None => principal,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AccessError {
    #[error("permission denied")]
    Denied,
    #[error("task ownership or channel management is required")]
    TaskNotOwned,
    #[error(transparent)]
    Board(#[from] BoardError),
}
