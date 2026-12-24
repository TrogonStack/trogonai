//! Opt-in bridge from a trusted project history to the membership endpoint.
//! The history must allow only the project host to publish. Retention checks
//! alone cannot establish the identity of a stream's publishers.

use anyhow::{Context as _, ensure};
use async_nats::{Client, jetstream};
use buffa::{Message as _, MessageName as _};
use trogon_decider_nats::projector::{CatchUpError, CatchUpOutcome, CheckpointSequence, ProjectionApply, Projector};
use trogon_decider_nats::{SubjectScope, require_protected_history};
use trogon_decider_nats_server::event_actor::{InvalidActorError, recorded_actor};
use trogon_decider_runtime::StreamEvent;
use trogon_identity_types::{PrincipalKind, SubjectPrincipalId};
use trogon_project_membership_domain::ProjectId;
use trogonai_proto::project_memberships::projects_v1alpha1::{ProjectAccessPreset, ProjectEvent, project_event::Event};

use crate::client::{self, Operation, Outcome};
use crate::constants::PROJECTOR_CHECKPOINT_BUCKET;
use crate::projector::{CheckpointError, KvCheckpoint};
use crate::subjects::hex;

pub struct ProjectCreationProjector {
    projector: Projector<KvCheckpoint>,
    apply: Apply,
}

impl ProjectCreationProjector {
    /// Opens existing resources only. The account's membership bucket and
    /// command endpoint must be dedicated to this tenant (ADR 0120).
    pub async fn open(
        nats: Client,
        tenant: &str,
        events_stream: &str,
        subject_prefix: &str,
        service_principal: &str,
    ) -> anyhow::Result<Self> {
        ensure!(!tenant.trim().is_empty(), "a project tenant is required");
        let scope = SubjectScope::new(subject_prefix)?;
        let service = SubjectPrincipalId::from_token(service_principal)?;
        let js = jetstream::new(nats.clone());
        let events = js.get_stream(events_stream).await.context("opening project history")?;
        let config = &events.cached_info().config;
        require_protected_history(config)?;
        ensure!(
            config.subjects == [scope.pattern()]
                && config.mirror.is_none()
                && config.sources.as_ref().is_none_or(Vec::is_empty)
                && config.republish.is_none(),
            "expected a dedicated project history with the configured subject scope"
        );
        let checkpoints = js.get_key_value(PROJECTOR_CHECKPOINT_BUCKET).await?;
        let key = format!(
            "projects.{}.{}.{}",
            hex(events_stream),
            hex(subject_prefix),
            hex(tenant)
        );
        // Full-stream replay preserves the original subject for the identity check.
        Ok(Self {
            projector: Projector::new(events.clone(), "project-creation", KvCheckpoint::new(checkpoints, key)),
            apply: Apply {
                nats,
                events,
                tenant_prefix: format!("{}{}.", scope.as_prefix(), hex(tenant)),
                service,
            },
        })
    }

    pub async fn catch_up(&mut self) -> Result<CatchUpOutcome, CatchUpError<CheckpointError, ApplyError>> {
        self.projector.catch_up(&self.apply).await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("invalid project creation record or subject")]
    InvalidProject,
    #[error(transparent)]
    Actor(#[from] InvalidActorError),
    #[error("could not verify the project's first event: {0}")]
    History(String),
    #[error(transparent)]
    Request(#[from] client::ClientError),
    #[error("membership establishment did not succeed: {0}")]
    Rejected(Outcome),
}

struct Apply {
    nats: Client,
    events: jetstream::stream::Stream,
    tenant_prefix: String,
    service: SubjectPrincipalId,
}

impl ProjectionApply for &Apply {
    type Error = ApplyError;

    async fn apply(&mut self, record: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        let sequence = CheckpointSequence::from(record.stream_position);
        let Some(project_token) = record.stream_id.strip_prefix(&self.tenant_prefix) else {
            return Ok(sequence);
        };
        if record.event.r#type != ProjectEvent::FULL_NAME {
            // The protected history can contain records owned by another
            // projector. They must not wedge this follower's checkpoint.
            return Ok(sequence);
        }
        let event = ProjectEvent::decode_from_slice(&record.event.content).map_err(|_| ApplyError::InvalidProject)?;
        let Event::ProjectCreated(created) = event.event.ok_or(ApplyError::InvalidProject)? else {
            return Ok(sequence);
        };
        let project = ProjectId::try_from(created.project_id.as_option().ok_or(ApplyError::InvalidProject)?)
            .map_err(|_| ApplyError::InvalidProject)?;
        if project_token != hex(project.as_str())
            || created.parent.as_option().is_none_or(|parent| parent.value.is_empty())
            || !matches!(
                created.initial_access_preset.as_known(),
                Some(ProjectAccessPreset::Inherited | ProjectAccessPreset::MembersOnly)
            )
        {
            return Err(ApplyError::InvalidProject);
        }
        let Some(actor) = recorded_actor(&record)?.filter(|actor| actor.kind() == PrincipalKind::Person) else {
            return Ok(sequence);
        };
        // A later creation cannot claim a legacy project that lacks an actor.
        let first = self
            .events
            .get_first_raw_message_by_subject(&record.stream_id, 1)
            .await
            .map_err(|error| ApplyError::History(error.to_string()))?;
        if first.sequence != sequence.as_u64() {
            return Ok(sequence);
        }
        let outcome = client::send(
            &self.nats,
            Operation::Establish {
                project: project.to_string(),
                administrator: actor.id().to_string(),
                service_principal: self.service.to_string(),
            },
        )
        .await?;
        match outcome {
            Outcome::Established { project: id } | Outcome::AlreadyEstablished { project: id }
                if id == project.as_str() =>
            {
                Ok(sequence)
            }
            other => Err(ApplyError::Rejected(other)),
        }
    }
}
