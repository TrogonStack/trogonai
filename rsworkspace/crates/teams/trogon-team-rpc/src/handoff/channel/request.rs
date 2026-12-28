use buffa::Message;
use std::num::NonZeroU64;
use trogon_peer_nats::PeerTenant;
use trogon_team::{ChannelScope, ChannelStreamId};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams as wire;

pub(super) enum Action {
    Create,
    Join(NonZeroU64),
    Leave(NonZeroU64),
    Archive(NonZeroU64),
    Post(NonZeroU64, wire::PostToChannelRequest),
    Advance(NonZeroU64, u64),
    Read(usize),
}

impl Action {
    pub(super) fn admin(&self) -> bool {
        matches!(self, Self::Create | Self::Archive(_))
    }
}

pub(super) struct Request {
    pub(super) stream: ChannelStreamId,
    pub(super) action: Action,
}

fn revision(value: Option<u64>) -> Result<NonZeroU64, Error> {
    value.and_then(NonZeroU64::new).ok_or(Error::InvalidInput)
}

macro_rules! decode {
    ($body:ident, $tenant:ident, $project:ident, $name:ident, $r:ident, $action:expr) => {{
        let $r = wire::$name::decode_from_slice($body).map_err(|_| Error::InvalidInput)?;
        if $r.project_id.as_option() != Some($project) {
            return Err(Error::Denied);
        }
        let scope = ChannelScope::new(
            $tenant.as_str(),
            &$project.value,
            $r.team_id.value.as_deref().ok_or(Error::InvalidInput)?,
            $r.channel_id.as_deref().ok_or(Error::InvalidInput)?,
        )
        .map_err(|_| Error::InvalidInput)?;
        Self {
            stream: ChannelStreamId::try_from(scope).map_err(|_| Error::InvalidInput)?,
            action: $action,
        }
    }};
}

impl Request {
    pub(super) fn query(&self) -> wire::GetTeamRequest {
        let scope = self.stream.scope();
        wire::GetTeamRequest {
            project_id: wire::ProjectId {
                value: scope.project_id.clone(),
            }
            .into(),
            team_id: wire::TeamId {
                value: Some(scope.team_id.clone()),
            }
            .into(),
        }
    }

    pub(super) fn decode(
        method: &str,
        body: &[u8],
        tenant: &PeerTenant,
        project: &wire::ProjectId,
    ) -> Result<Self, Error> {
        if body.len() > 64 * 1024 {
            return Err(Error::InvalidInput);
        }
        Ok(match method {
            "CreateChannel" => decode!(body, tenant, project, CreateChannelRequest, r, Action::Create),
            "JoinChannel" => decode!(
                body,
                tenant,
                project,
                JoinChannelRequest,
                r,
                Action::Join(revision(r.expected_revision)?)
            ),
            "LeaveChannel" => decode!(
                body,
                tenant,
                project,
                LeaveChannelRequest,
                r,
                Action::Leave(revision(r.expected_revision)?)
            ),
            "ArchiveChannel" => decode!(
                body,
                tenant,
                project,
                ArchiveChannelRequest,
                r,
                Action::Archive(revision(r.expected_revision)?)
            ),
            "PostToChannel" => decode!(
                body,
                tenant,
                project,
                PostToChannelRequest,
                r,
                Action::Post(revision(r.expected_revision)?, r)
            ),
            "AdvanceReaderCursor" => decode!(
                body,
                tenant,
                project,
                AdvanceReaderCursorRequest,
                r,
                Action::Advance(revision(r.expected_revision)?, r.cursor.ok_or(Error::InvalidInput)?)
            ),
            "ReadChannel" => decode!(
                body,
                tenant,
                project,
                ReadChannelRequest,
                r,
                Action::Read(match r.limit {
                    None | Some(0) => 32,
                    Some(n) => n.min(128) as usize,
                })
            ),
            _ => return Err(Error::NotFound),
        })
    }
}
