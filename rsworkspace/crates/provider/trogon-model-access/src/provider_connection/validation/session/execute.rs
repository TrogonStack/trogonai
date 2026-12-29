//! A caller may propose a turn against an already approved Session. The
//! deployment owns the Session, route, writer, journal and host component.

use crate::provider_connection::constants::MAX_TURN_PROMPT_BYTES;
use std::sync::Arc;

use buffa::Message as _;
use trogon_decider_runtime::{StreamAppend, StreamPosition};
use trogon_secrets_client::ReleaseClient;
use trogon_session_plan::{ManagedPlanSourceLease, ManagedTurnPins, PlanError, PlanOwners};
use trogon_session_store::{
    AssistantOutcome, AssistantOutcomeAuthority, AssistantOutcomeCommand, AssistantStartAuthority,
    SessionAdmissionLease, SessionError, UserMessageAuthority,
};
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_harness_gateway::HostProviderBackend;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::*;
use crate::provider_connection::settings_rpc::Caller;

fn turn_plan_error(error: PlanError) -> TurnError {
    match error {
        PlanError::InvalidPlan | PlanError::Wire | PlanError::Limit | PlanError::Variables => TurnError::Invalid,
        PlanError::SourceUnavailable | PlanError::AuthorityWithdrawn => TurnError::Unavailable,
        _ => TurnError::Denied,
    }
}

#[derive(Clone)]
pub struct TurnHost {
    pub outcome_writer: SubjectPrincipal,
    /// Release and audience measured by the deployment, independent of model policy.
    pub installed_driver: trogon_session_plan::wire::plan::ModelDriverRef,
    pub audience: NatsToken,
    pub completions: Arc<PrimaryCompletionJournal>,
    pub supervisor: Arc<SupervisorReady>,
    pub custody: ReleaseClient<async_nats::Client, SystemClock>,
}

/// An independently approved turn. The supervised Session supplies its plan owners and storage.
pub struct ManagedTurnCall<'a, A = ApprovedTurn> {
    pub access: &'a ApprovedPrimaryAccess,
    pub approval: A,
    pub caller: &'a Caller,
    pub request: TurnRequest<'a>,
    pub host: TurnHost,
}

// Both entry points resolve only after authenticating the live Started digest.
// The RPC has a reader, never a caller-provided approval or digest.
trait ResolveTurn: Send {
    fn resolve(
        self,
        tenant: &TenantAccount,
        pins: &ManagedTurnPins,
    ) -> impl Future<Output = Result<ApprovedTurn, GrantError>> + Send;
}

impl ResolveTurn for ApprovedTurn {
    async fn resolve(self, _: &TenantAccount, _: &ManagedTurnPins) -> Result<ApprovedTurn, GrantError> {
        Ok(self)
    }
}

pub(in crate::provider_connection) enum TurnInventory<'a> {
    Immediate(&'a AttemptApprovals),
    #[cfg(any(test, feature = "team-sessions"))]
    Enrolled(&'a AttemptApprovals),
}

impl ResolveTurn for TurnInventory<'_> {
    async fn resolve(self, tenant: &TenantAccount, pins: &ManagedTurnPins) -> Result<ApprovedTurn, GrantError> {
        let access = TurnAccessPins {
            tenant: tenant.clone(),
            pins: pins.clone(),
        };
        match self {
            Self::Immediate(reader) => reader.watch_turn(access).await,
            #[cfg(any(test, feature = "team-sessions"))]
            Self::Enrolled(reader) => reader.wait_for_turn(access).await,
        }
    }
}

#[derive(Clone, Copy)]
pub struct TurnRequest<'a> {
    pub project: &'a str,
    pub connection: &'a str,
    pub revision: StreamPosition,
    pub id: Uuid,
    pub text: &'a str,
}

pub struct TurnReply {
    pub model: String,
    pub text: String,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum TurnError {
    #[error("invalid Session turn")]
    Invalid,
    #[error("Session turn is not authorized")]
    Denied,
    #[error("Session authority is unavailable")]
    Unavailable,
    #[error("the Session turn outcome is unknown")]
    OutcomeUnknown,
}

impl From<GrantError> for TurnError {
    fn from(error: GrantError) -> Self {
        match error {
            GrantError::Unavailable | GrantError::Route(SessionRouteError::Unavailable) => Self::Unavailable,
            GrantError::Replay | GrantError::ClaimUnconfirmed => Self::OutcomeUnknown,
            _ => Self::Denied,
        }
    }
}

impl From<SessionError> for TurnError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::Limit | SessionError::MalformedWire => Self::Invalid,
            SessionError::AppendUnknown => Self::OutcomeUnknown,
            SessionError::Persistence(_) | SessionError::Authentication(_) => Self::Unavailable,
            _ => Self::Denied,
        }
    }
}

fn encode_turn_prompt(ids: &PrimaryTurnIds, key: &SessionKey, text: &str) -> Result<Zeroizing<Vec<u8>>, TurnError> {
    let mut message = wire::CanonicalMessage {
        message_id: ids.user.to_string(),
        role: wire::MessageRole::User.into(),
        content: vec![wire::ContentBlock {
            kind: Some(wire::content_block::Kind::Text(text.into())),
            ..Default::default()
        }],
        ..Default::default()
    };
    let now = SystemClock
        .system_time()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| TurnError::Unavailable)?;
    let created = message.created_at.get_or_insert_default();
    created.seconds = i64::try_from(now.as_secs()).map_err(|_| TurnError::Unavailable)?;
    created.nanos = now.subsec_nanos() as i32;
    Ok(Zeroizing::new(
        wire::RecordUserMessage {
            session_id: key.session_id().to_owned(),
            turn_id: ids.turn.clone(),
            message: message.into(),
        }
        .encode_to_vec(),
    ))
}

impl<E: ReadyEvidenceReader + 'static, L: ReadyLaunchAuthority + 'static> SessionRoutes<E, L>
where
    L::Lease: 'static,
{
    pub(crate) async fn authorize_managed_worker<S, O, C>(
        &self,
        runtime: &SupervisedSession<S, O, C>,
        access: &ApprovedPrimaryAccess,
        host: &TurnHost,
        product: &[u8; 32],
    ) -> Result<
        (
            (String, String),
            CombinedLease<
                super::ReadyLease<L::Lease, trogon_session_plan::PlanAdmissionLease<O::SourceLease, O::PlanLease>>,
                ApprovalLease,
            >,
        ),
        TurnError,
    >
    where
        S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
        O: PlanOwners<PlanLease: ManagedPlanSourceLease>,
        C: SessionFactCodec,
    {
        if host.outcome_writer.kind() != trogon_identity_types::PrincipalKind::Service
            || access.reader.kind() != trogon_identity_types::PrincipalKind::Person
        {
            return Err(TurnError::Denied);
        }
        let reads = runtime
            .turn_reader(&self.tenant, &access.key)
            .map_err(turn_plan_error)?;
        self.authorize_worker(&reads, access, host, product).await
    }

    pub(crate) async fn authorize_worker<S, A, C>(
        &self,
        runtime: &SessionRuntime<S, A, C>,
        access: &ApprovedPrimaryAccess,
        host: &TurnHost,
        product: &[u8; 32],
    ) -> Result<
        (
            (String, String),
            trogon_session_plan::CombinedLease<super::ReadyLease<L::Lease, A::Lease>, ApprovalLease>,
        ),
        TurnError,
    >
    where
        S: StreamRead<SessionKey>,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity>,
        C: SessionFactCodec,
    {
        if access.tenant != self.tenant
            || host.installed_driver != access.driver
            || host.audience != access.audience
            || !host.completions.belongs_to(&self.tenant)
        {
            return Err(TurnError::Denied);
        }
        let digest = wire::Digest {
            algorithm: "sha256".into(),
            value: access.plan_digest.to_vec(),
        };
        let (route, launch, _) = self
            .verify_leased(runtime, &access.reader, &access.key, &access.attempt, &digest)
            .await
            .map_err(GrantError::Route)?;
        if &route.launch().product_artifact_digest != product || !host.supervisor.confirms(&route).await {
            return Err(TurnError::Denied);
        }
        host.completions.current().await?;
        let approval = access
            .authorize(&access.reader, &route)
            .await?
            .ok_or(TurnError::Denied)?;
        let plan = route.identity();
        let key = (
            plan.project_id().value.clone(),
            plan.primary().route.connection_id.value.clone(),
        );
        Ok((key, trogon_session_plan::CombinedLease::new(launch, approval)))
    }

    async fn check_turn_route(&self, route: &VerifiedReadyRoute, request: TurnRequest<'_>) -> Result<(), TurnError> {
        let identity = route.identity();
        if identity.project_id().value != request.project
            || identity.primary().route.connection_id.value != request.connection
        {
            return Err(TurnError::Denied);
        }
        if let Some(revision) = route.oauth_revision {
            return if request.revision.as_u64() == revision {
                Ok(())
            } else {
                Err(TurnError::Denied)
            };
        }
        let id = ProviderConnectionId::parse(request.connection).map_err(|_| TurnError::Invalid)?;
        let history = &self.stores.history;
        let subject = history.subject(&self.tenant, &id).map_err(|_| TurnError::Denied)?;
        let snapshot = history
            .read_history(&subject, &id)
            .await
            .map_err(|_| TurnError::Unavailable)?;
        if snapshot.position() != Some(request.revision)
            || match_route(request.project, &identity.primary().route, &snapshot.state).is_err()
        {
            return Err(TurnError::Denied);
        }
        Ok(())
    }

    pub(crate) fn supports_messages(&self, model: &str) -> bool {
        self.oauth.as_ref().is_some_and(|oauth| {
            oauth.route.protocol == oauth::PersonalProtocol::Messages
                && oauth.route.streaming()
                && oauth.route.model == model
        })
    }

    /// Count the same canonical input without starting a turn or recording prompt history.
    pub(crate) async fn count_tokens<S, A, C>(
        self: &Arc<Self>,
        runtime: &Arc<SessionRuntime<S, A, C>>,
        access: &ApprovedPrimaryAccess,
        caller: &Caller,
        request: TurnRequest<'_>,
        host: &TurnHost,
    ) -> Result<u64, TurnError>
    where
        S: StreamRead<SessionKey>,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity>,
        C: SessionFactCodec,
    {
        if caller.person.kind() != trogon_identity_types::PrincipalKind::Person
            || caller.tenant != self.tenant
            || caller.tenant != access.tenant
            || caller.person != access.reader
            || !self.supports_messages(&access.model)
            || host.installed_driver != access.driver
            || host.audience != access.audience
        {
            return Err(TurnError::Denied);
        }
        let oauth = self.oauth.as_ref().ok_or(TurnError::Denied)?;
        let digest = wire::Digest {
            algorithm: "sha256".into(),
            value: access.plan_digest.to_vec(),
        };
        let grant = self
            .issue_primary(runtime, &caller.person, &access.key, &access.attempt, &digest, access)
            .await?;
        grant
            .during_turn(async {
                let current = grant.revalidate().await?;
                self.check_turn_route(&current, request).await?;
                if !host.supervisor.confirms(&current).await {
                    return Err(TurnError::Denied);
                }
                let count = oauth
                    .relay
                    .count_tokens(request.id, &access.model, request.text)
                    .await
                    .map_err(|_| TurnError::Unavailable)?;
                self.check_turn_route(&grant.revalidate().await?, request).await?;
                Ok(count)
            })
            .await?
    }

    /// The delivery callback can drive the approved backend, but its return
    /// value cannot supply assistant text or attest to a durable completion.
    pub async fn execute_turn<S, A, C, F, Fut>(
        self: &Arc<Self>,
        runtime: &Arc<SessionRuntime<S, A, C>>,
        access: &ApprovedPrimaryAccess,
        caller: &Caller,
        request: TurnRequest<'_>,
        host: TurnHost,
        deliver: F,
    ) -> Result<TurnReply, TurnError>
    where
        S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
        A: UserMessageAuthority<PlanIdentity = ManagedReadyPlanIdentity>
            + AssistantStartAuthority
            + AssistantOutcomeAuthority
            + 'static,
        C: SessionFactCodec + 'static,
        F: FnOnce(Arc<dyn HostProviderBackend>, String) -> Fut + Send,
        Fut: Future<Output = Result<(), TurnError>> + Send,
    {
        self.drive_turn(runtime, access, caller, request, host, TurnDrive::Execute(deliver))
            .await
    }

    /// Read an already sealed, confirmed completion without delivering, starting,
    /// recording, appending history or claiming a provider invocation.
    pub async fn confirm_completed_turn<S, A, C>(
        self: &Arc<Self>,
        runtime: &Arc<SessionRuntime<S, A, C>>,
        access: &ApprovedPrimaryAccess,
        caller: &Caller,
        request: TurnRequest<'_>,
        host: TurnHost,
    ) -> Result<TurnReply, TurnError>
    where
        S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
        A: UserMessageAuthority<PlanIdentity = ManagedReadyPlanIdentity>
            + AssistantStartAuthority
            + AssistantOutcomeAuthority
            + 'static,
        C: SessionFactCodec + 'static,
    {
        self.drive_turn(runtime, access, caller, request, host, TurnDrive::<NoDelivery>::Confirm)
            .await
    }

    /// Drive one turn under independent [`ApprovedTurn`] pins, a retained turn
    /// lease, authenticated Started digest, distinct outcome writer and
    /// journal-backed completion evidence. Existing
    /// [`Self::execute_turn`] stays available for unmanaged admission.
    pub async fn execute_managed_turn<S, O, C, F, Fut>(
        self: &Arc<Self>,
        runtime: &SupervisedSession<S, O, C>,
        call: ManagedTurnCall<'_>,
        deliver: F,
    ) -> Result<TurnReply, TurnError>
    where
        S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
        O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
        C: SessionFactCodec + 'static,
        F: FnOnce(Arc<dyn HostProviderBackend>, String) -> Fut + Send,
        Fut: Future<Output = Result<(), TurnError>> + Send,
    {
        self.drive_managed_turn(runtime, call, TurnDrive::Execute(deliver))
            .await
    }

    pub(in crate::provider_connection) async fn execute_watched_turn<S, O, C, F, Fut>(
        self: &Arc<Self>,
        runtime: &SupervisedSession<S, O, C>,
        call: ManagedTurnCall<'_, TurnInventory<'_>>,
        deliver: F,
    ) -> Result<TurnReply, TurnError>
    where
        S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
        O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
        C: SessionFactCodec + 'static,
        F: FnOnce(Arc<dyn HostProviderBackend>, String) -> Fut + Send,
        Fut: Future<Output = Result<(), TurnError>> + Send,
    {
        self.drive_managed_turn(runtime, call, TurnDrive::Execute(deliver))
            .await
    }

    /// Confirm a sealed completion under the same managed turn composition as
    /// [`Self::execute_managed_turn`], without delivering or claiming a provider
    /// invocation.
    pub async fn confirm_managed_turn<S, O, C>(
        self: &Arc<Self>,
        runtime: &SupervisedSession<S, O, C>,
        call: ManagedTurnCall<'_>,
    ) -> Result<TurnReply, TurnError>
    where
        S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
        O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
        C: SessionFactCodec + 'static,
    {
        self.drive_managed_turn(runtime, call, TurnDrive::<NoDelivery>::Confirm)
            .await
    }

    /// Confirm through a read-only approval inventory after the Started digest,
    /// matching [`Self::execute_watched_turn`]. Never mints approvals.
    #[cfg(any(test, feature = "trusted-acp-peer"))]
    pub(in crate::provider_connection) async fn confirm_watched_turn<S, O, C>(
        self: &Arc<Self>,
        runtime: &SupervisedSession<S, O, C>,
        call: ManagedTurnCall<'_, TurnInventory<'_>>,
    ) -> Result<TurnReply, TurnError>
    where
        S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
        O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
        C: SessionFactCodec + 'static,
    {
        self.drive_managed_turn(runtime, call, TurnDrive::<NoDelivery>::Confirm)
            .await
    }

    async fn drive_turn<S, A, C, F, Fut>(
        self: &Arc<Self>,
        runtime: &Arc<SessionRuntime<S, A, C>>,
        access: &ApprovedPrimaryAccess,
        caller: &Caller,
        request: TurnRequest<'_>,
        host: TurnHost,
        drive: TurnDrive<F>,
    ) -> Result<TurnReply, TurnError>
    where
        S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
        A: UserMessageAuthority<PlanIdentity = ManagedReadyPlanIdentity>
            + AssistantStartAuthority
            + AssistantOutcomeAuthority
            + 'static,
        C: SessionFactCodec + 'static,
        F: FnOnce(Arc<dyn HostProviderBackend>, String) -> Fut + Send,
        Fut: Future<Output = Result<(), TurnError>> + Send,
    {
        if request.id.is_nil() || request.text.trim().is_empty() || request.text.len() > MAX_TURN_PROMPT_BYTES {
            return Err(TurnError::Invalid);
        }
        if caller.person.kind() != trogon_identity_types::PrincipalKind::Person
            || caller.tenant != self.tenant
            || caller.tenant != access.tenant
            || caller.person != access.reader
            || host.installed_driver != access.driver
            || host.audience != access.audience
            || !host.completions.belongs_to(&self.tenant)
        {
            return Err(TurnError::Denied);
        }
        let reader = &caller.person;
        let key = &access.key;
        let attempt = &access.attempt;
        let digest = wire::Digest {
            algorithm: "sha256".into(),
            value: access.plan_digest.to_vec(),
        };
        let issue = async || self.issue_primary(runtime, reader, key, attempt, &digest, access).await;
        let evidence = async || {
            runtime
                .authorize_ready_evidence(reader, key, attempt, &digest)
                .await?
                .ok_or(TurnError::Denied)
        };
        let entrance = issue().await?;
        if !host.supervisor.confirms(&entrance.revalidate().await?).await {
            return Err(TurnError::Denied);
        }
        let ids = PrimaryTurnIds::derive(request.id, caller, key);
        let prompt = ManagedTurnPins::digest_prompt_text(request.text);
        let assistant = ids.assistant.to_string();

        entrance
            .during_turn(async {
                let observed = evidence().await?;
                let model = observed.identity().primary_model_name().to_owned();
                if model.len() > 512 {
                    return Err(TurnError::Denied);
                }
                self.check_turn_route(&entrance.revalidate().await?, request).await?;
                match (&drive, observed.prompt_digest(&ids.turn)) {
                    (_, Some(stored)) if stored != prompt => return Err(TurnError::Denied),
                    (_, Some(_)) => {}
                    (TurnDrive::Confirm, None) => return Err(TurnError::OutcomeUnknown),
                    (TurnDrive::Execute(_), None) => {
                        let command = encode_turn_prompt(&ids, key, request.text)?;
                        runtime
                            .record_user_message(reader, key, attempt, &digest, &command)
                            .await?;
                    }
                }
                let ready = evidence().await?;
                if ready.prompt_digest(&ids.turn) != Some(prompt) {
                    return Err(TurnError::Denied);
                }
                let started = ready.new_turn_starts().iter().any(|start| start.turn_id == ids.turn);
                let record = matches!(&drive, TurnDrive::Execute(_));
                if record {
                    let start = wire::StartAssistantMessage {
                        session_id: key.session_id().into(),
                        message_id: assistant.clone(),
                        turn_id: ids.turn.clone(),
                        model: model.clone(),
                        ..Default::default()
                    };
                    self.check_turn_route(&entrance.revalidate().await?, request).await?;
                    runtime
                        .start_assistant_message(reader, key, attempt, &digest, &start.encode_to_vec())
                        .await?;
                } else if ready.assistant_outcome(&assistant) != Some(AssistantOutcome::Completed)
                    || ready.has_outcome_anomaly(&assistant)
                {
                    return Err(TurnError::OutcomeUnknown);
                }
                let grant = Arc::new(issue().await?);
                self.check_turn_route(&grant.revalidate().await?, request).await?;
                let scope = grant.completion_scope(ids.assistant, &prompt, &host.outcome_writer, &ids.turn);
                if let TurnDrive::Execute(deliver) = drive
                    && !started
                {
                    if grant.primary_invocation_id(&ids.turn)? != ids.assistant {
                        return Err(TurnError::Denied);
                    }
                    #[cfg(test)]
                    {
                        *grant.transport.lock().unwrap() = self.turn_transport.lock().unwrap().take();
                    }
                    let backend = Arc::new(grant.bind_primary(PrimaryHostOperation {
                        turn_id: ids.turn.clone(),
                        outcome_writer: host.outcome_writer.clone(),
                        completions: host.completions.clone(),
                        installed_driver: host.installed_driver,
                        supervisor: host.supervisor,
                        audience: host.audience,
                        custody: host.custody,
                    })?);
                    deliver(backend, request.text.into()).await?;
                }

                // An existing start may have reached the provider even when no
                // response was observed. Only reconcile the exact sealed command.
                let bytes = host
                    .completions
                    .read(&scope)
                    .await
                    .map_err(|_| TurnError::OutcomeUnknown)?
                    .ok_or(TurnError::OutcomeUnknown)?;
                let completion =
                    wire::CompleteAssistantMessage::decode_from_slice(&bytes).map_err(|_| TurnError::OutcomeUnknown)?;
                if completion.session_id != key.session_id()
                    || completion.turn_id != ids.turn
                    || completion.message.message_id != assistant
                    || completion.message.model.as_deref() != Some(model.as_str())
                {
                    return Err(TurnError::OutcomeUnknown);
                }
                self.check_turn_route(&grant.revalidate().await?, request).await?;
                if record {
                    runtime
                        .record_assistant_outcome(
                            &host.outcome_writer,
                            key,
                            attempt,
                            &digest,
                            AssistantOutcomeCommand::Complete(&bytes),
                        )
                        .await
                        .map_err(|_| TurnError::OutcomeUnknown)?;
                }
                let confirmed = evidence().await?;
                if confirmed.prompt_digest(&ids.turn) != Some(prompt)
                    || confirmed.assistant_outcome(&assistant) != Some(AssistantOutcome::Completed)
                    || confirmed.has_outcome_anomaly(&assistant)
                {
                    return Err(TurnError::OutcomeUnknown);
                }
                self.check_turn_route(&grant.revalidate().await?, request).await?;
                let [block] = completion.message.content.as_slice() else {
                    return Err(TurnError::OutcomeUnknown);
                };
                let Some(wire::content_block::Kind::Text(text)) = &block.kind else {
                    return Err(TurnError::OutcomeUnknown);
                };
                Ok(TurnReply {
                    model,
                    text: text.clone(),
                    input_tokens: completion.message.usage.input_tokens,
                    output_tokens: completion.message.usage.output_tokens,
                })
            })
            .await?
    }

    async fn drive_managed_turn<S, O, C, F, Fut>(
        self: &Arc<Self>,
        runtime: &SupervisedSession<S, O, C>,
        call: ManagedTurnCall<'_, impl ResolveTurn>,
        drive: TurnDrive<F>,
    ) -> Result<TurnReply, TurnError>
    where
        S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
        O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
        C: SessionFactCodec + 'static,
        F: FnOnce(Arc<dyn HostProviderBackend>, String) -> Fut + Send,
        Fut: Future<Output = Result<(), TurnError>> + Send,
    {
        let ManagedTurnCall {
            access,
            approval,
            caller,
            request,
            host,
        } = call;
        if request.id.is_nil() || request.text.trim().is_empty() || request.text.len() > MAX_TURN_PROMPT_BYTES {
            return Err(TurnError::Invalid);
        }
        if caller.person.kind() != trogon_identity_types::PrincipalKind::Person
            || caller.tenant != self.tenant
            || caller.tenant != access.tenant
            || caller.person != access.reader
            || host.installed_driver != access.driver
            || host.audience != access.audience
            || !host.completions.belongs_to(&self.tenant)
            || host.outcome_writer == caller.person
        {
            return Err(TurnError::Denied);
        }
        let reader = &caller.person;
        let key = &access.key;
        let attempt = &access.attempt;
        let digest = wire::Digest {
            algorithm: "sha256".into(),
            value: access.plan_digest.to_vec(),
        };
        let reads = runtime.turn_reader(&self.tenant, key).map_err(turn_plan_error)?;
        let entrance = self
            .issue_primary(&reads, reader, key, attempt, &digest, access)
            .await?;
        entrance
            .during_turn(async {
                let route = entrance.revalidate().await?;
                let pins = managed_turn_pins(ManagedTurnDriveParts {
                    actor: caller,
                    outcome_writer: host.outcome_writer.clone(),
                    key: key.clone(),
                    plan_digest: access.plan_digest,
                    execution_attempt_id: attempt,
                    started_digest: route.launch().start_digest,
                    request_id: request.id,
                    prompt_text: request.text,
                })
                .map_err(turn_plan_error)?;
                let approval = approval.resolve(&self.tenant, &pins).await?;
                let owners = compose_managed_turn_owners(
                    runtime.turn_owners(),
                    approval,
                    &self.tenant,
                    pins,
                    host.completions.clone(),
                    entrance.retain_completion_seal()?,
                )
                .map_err(|_| TurnError::Denied)?;
                // A missing writer grant must stop even the initial provider call.
                let writer = owners
                    .authorize_source(&host.outcome_writer, key)
                    .await
                    .map_err(turn_plan_error)?;
                let writes = runtime.turn_runtime(Arc::new(owners)).map_err(turn_plan_error)?;
                tokio::select! {
                    biased;
                    () = writer.withdrawn() => Err(TurnError::Denied),
                    () = tokio::time::sleep_until(writer.deadline().into()) => Err(TurnError::Denied),
                    result = self.drive_turn(&writes, access, caller, request, host, drive) => {
                        writer.require_live().map_err(|_| TurnError::Denied)?;
                        result
                    }
                }
            })
            .await?
    }
}

type NoDelivery = fn(Arc<dyn HostProviderBackend>, String) -> std::future::Ready<Result<(), TurnError>>;

/// Internal typed mode for [`SessionRoutes::drive_turn`]. Confirm never carries a
/// delivery callback, so it cannot start, claim or deliver.
enum TurnDrive<F> {
    Execute(F),
    Confirm,
}
