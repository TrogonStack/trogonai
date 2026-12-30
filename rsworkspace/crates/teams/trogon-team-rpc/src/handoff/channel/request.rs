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
    PrepareRotation {
        expected: NonZeroU64,
        successor_id: String,
    },
    Rotate {
        expected: NonZeroU64,
        successor_id: String,
        successor_revision: NonZeroU64,
    },
    Post(NonZeroU64, Box<wire::PostToChannelRequest>),
    Advance(NonZeroU64, u64),
    Read(usize, Option<u64>),
}

pub(super) enum Request {
    List {
        project: String,
        team: String,
        page_size: Option<u32>,
        after_channel_id: Option<String>,
    },
    Named {
        stream: ChannelStreamId,
        action: Action,
    },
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
        let team_id = $r.team_id.value.as_deref().ok_or(Error::InvalidInput)?;
        let scope = ChannelScope::new(
            $tenant.as_str(),
            &$project.value,
            team_id,
            $r.channel_id.as_deref().ok_or(Error::InvalidInput)?,
        )
        .map_err(|_| Error::InvalidInput)?;
        Self::Named {
            stream: ChannelStreamId::try_from(scope).map_err(|_| Error::InvalidInput)?,
            action: $action,
        }
    }};
}

impl Request {
    pub(super) fn admin(&self) -> bool {
        matches!(
            self,
            Self::Named {
                action: Action::Create | Action::Archive(_) | Action::PrepareRotation { .. } | Action::Rotate { .. },
                ..
            }
        )
    }

    pub(super) fn team_id(&self) -> &str {
        match self {
            Self::List { team, .. } => team.as_str(),
            Self::Named { stream, .. } => &stream.scope().team_id,
        }
    }

    pub(super) fn query(&self, project: &wire::ProjectId) -> wire::GetTeamRequest {
        wire::GetTeamRequest {
            project_id: project.clone().into(),
            team_id: wire::TeamId {
                value: Some(self.team_id().to_owned()),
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
            "PrepareChannelRotation" => decode!(
                body,
                tenant,
                project,
                PrepareChannelRotationRequest,
                r,
                Action::PrepareRotation {
                    expected: revision(r.expected_revision)?,
                    successor_id: r.successor_channel_id.ok_or(Error::InvalidInput)?,
                }
            ),
            "RotateChannel" => decode!(
                body,
                tenant,
                project,
                RotateChannelRequest,
                r,
                Action::Rotate {
                    expected: revision(r.expected_revision)?,
                    successor_id: r.successor_channel_id.ok_or(Error::InvalidInput)?,
                    successor_revision: revision(r.successor_revision)?,
                }
            ),
            "PostToChannel" => decode!(
                body,
                tenant,
                project,
                PostToChannelRequest,
                r,
                Action::Post(revision(r.expected_revision)?, Box::new(r))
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
                Action::Read(
                    match r.limit {
                        None | Some(0) => 32,
                        Some(n) => n.min(128) as usize,
                    },
                    r.after_revision
                )
            ),
            "ListChannels" => {
                let r = wire::ListChannelsRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                if r.project_id.as_option() != Some(project) {
                    return Err(Error::Denied);
                }
                let team_id = r.team_id.value.as_deref().ok_or(Error::InvalidInput)?;
                if !super::super::opaque(team_id) {
                    return Err(Error::InvalidInput);
                }
                Self::List {
                    project: project.value.clone(),
                    team: team_id.to_owned(),
                    page_size: r.page_size,
                    after_channel_id: r.after_channel_id,
                }
            }
            _ => return Err(Error::NotFound),
        })
    }
}
