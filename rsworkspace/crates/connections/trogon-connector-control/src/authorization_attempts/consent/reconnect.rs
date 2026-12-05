use std::collections::BTreeSet;

use buffa_types::google::protobuf::Timestamp;
use connections_v1::{ConnectionLifecycle, authentication::Method};

use super::*;

/// Consent input resolved by the trusted gateway against the committed configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedReconnect {
    pub consent: ResolvedStartConnect,
    pub configuration_digest: types::Digest,
}

struct ReconnectTarget {
    parent: types::ProjectResourceParent,
    connection: types::ConnectionId,
    revision: u64,
}

impl ReconnectTarget {
    fn from_request(request: &control_v1::ReconnectRequest) -> Result<Self, ConsentError> {
        let resource = request
            .resource
            .as_option()
            .ok_or_else(|| invalid("connection resource is required"))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("connection parent is required"))?;
        require_project(&parent)?;
        let connection = resource
            .connection_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .cloned()
            .ok_or_else(|| invalid("connection id is required"))?;
        let revision = request
            .mutation
            .as_option()
            .and_then(|mutation| mutation.expected_revision)
            .filter(|revision| *revision > 0)
            .ok_or_else(|| invalid("expected revision is required"))?;
        if request.expected_authorization_generation == 0 {
            return Err(invalid("expected authorization generation is required"));
        }
        Ok(Self {
            parent,
            connection,
            revision,
        })
    }

    fn verify_loaded(&self, connection: &Connection) -> Result<(), ConsentError> {
        if connection.id.as_option() != Some(&self.connection)
            || connection.resource_parent.as_option() != Some(&self.parent)
        {
            return Err(ConsentError::ResourceNotAvailable);
        }
        Ok(())
    }

    fn begin_request(
        &self,
        request: &control_v1::ReconnectRequest,
        connection: &Connection,
        resolved: ResolvedReconnect,
        attempt_id: &types::AuthorizationAttemptId,
        expires_at: Timestamp,
    ) -> Result<BeginAuthorization, ConsentError> {
        match connection.lifecycle.as_known() {
            Some(
                ConnectionLifecycle::Active
                | ConnectionLifecycle::Degraded
                | ConnectionLifecycle::ReconnectRequired
                | ConnectionLifecycle::Suspended,
            ) => {}
            Some(ConnectionLifecycle::Revoked | ConnectionLifecycle::Aborted) => {
                return Err(ConsentError::TerminalConnection);
            }
            _ => return Err(ConsentError::ResourceNotAvailable),
        }
        let ResolvedReconnect {
            consent,
            configuration_digest,
        } = resolved;
        let configuration = connection
            .configuration
            .as_option()
            .ok_or(ConsentError::ResourceNotAvailable)?;
        if configuration.configuration_digest.as_option() != Some(&configuration_digest) {
            return Err(ConsentError::RevisionConflict);
        }
        let config = configuration
            .configuration
            .as_option()
            .ok_or(ConsentError::ResourceNotAvailable)?;
        if connection.owner.as_option() != Some(&consent.owner)
            || connection.connector_release_ref.as_option() != Some(&consent.release)
            || connection.provider_app_ref.as_option() != Some(&consent.app)
            || config.connector_release_ref.as_option() != Some(&consent.release)
            || config.provider_app_ref.as_option() != Some(&consent.app)
        {
            return Err(ConsentError::RevisionConflict);
        }
        validate_owner_enabled(&consent.owner)?;
        verify_method(config, &consent)?;
        verify_scopes(config, request, &consent.authority)?;
        let authorization = connection
            .authorization
            .as_option()
            .ok_or(ConsentError::ResourceNotAvailable)?;
        if authorization.authorization_generation != request.expected_authorization_generation {
            return Err(ConsentError::RevisionConflict);
        }
        let fingerprint = authorization
            .provider_account
            .as_option()
            .filter(|account| account.subject_kind == config.actor_subject_kind)
            .and_then(|account| account.fingerprint.as_option())
            .cloned()
            .ok_or(ConsentError::AccountMismatch)?;
        let target = attempts_v1::AuthorizationTarget {
            connection_id: self.connection.clone().into(),
            owner: consent.owner.into(),
            connector_release: consent.release.into(),
            provider_app: consent.app.into(),
            reconnect: attempts_v1::Reconnect {
                expected_authorization_generation: authorization.authorization_generation,
                expected_fingerprint: fingerprint.into(),
            }
            .into(),
            resource_parent: self.parent.clone().into(),
            own_grant: consent.own_grant.into(),
        };
        let BrowserProof {
            state_nonce_id,
            state_signing_version,
            browser_binding_digest,
            initiator_binding,
        } = consent.browser;
        Ok(BeginAuthorization(attempts_v1::BeginAuthorization {
            attempt_id: attempt_id.clone().into(),
            target: target.into(),
            request: attempts_v1::AuthorizationRequest {
                authority: consent.authority.into(),
                resource: consent.resource.into(),
                redirect_uri: consent.redirect_uri.into(),
                expected_issuer: consent.expected_issuer.into(),
                response_issuer_required: consent.response_issuer_required,
                discovery: consent.discovery.into(),
            }
            .into(),
            callback: attempts_v1::CallbackBinding {
                state_nonce_id: state_nonce_id.into(),
                state_signing_version: state_signing_version.into(),
                browser_binding_digest: browser_binding_digest.into(),
                initiator_binding: initiator_binding.into(),
            }
            .into(),
            capsule_ref: Default::default(),
            expires_at: expires_at.into(),
            resource_parent: self.parent.clone().into(),
        }))
    }
}

fn verify_method(
    config: &connections_v1::ConnectionConfiguration,
    consent: &ResolvedStartConnect,
) -> Result<(), ConsentError> {
    let method = config
        .authentication
        .as_option()
        .and_then(|authentication| authentication.method.as_ref());
    let matches = match method {
        Some(Method::OauthAuthorizationGrant(_)) => consent.resource.is_none() && consent.own_grant.is_none(),
        Some(Method::McpOauth(mcp)) => {
            mcp.resource_uri.as_option() == consent.resource.as_ref()
                && mcp.issuer.as_option() == Some(&consent.expected_issuer)
                && consent.resource.is_some()
                && consent.own_grant.is_none()
        }
        Some(Method::UserExchange(exchange)) => {
            matches!(
                exchange.subject_source,
                Some(connections_v1::user_exchange_grant::SubjectSource::OwnGrant(_))
            ) && consent.resource.is_none()
                && consent
                    .own_grant
                    .as_ref()
                    .is_some_and(|own_grant| own_grant.actor_app_ref.as_option() == exchange.actor_app_ref.as_option())
        }
        _ => false,
    };
    if !matches {
        return Err(ConsentError::UnsupportedMethod);
    }
    Ok(())
}

fn verify_scopes(
    config: &connections_v1::ConnectionConfiguration,
    request: &control_v1::ReconnectRequest,
    authority: &attempts_v1::RequestedAuthority,
) -> Result<(), ConsentError> {
    let additional: BTreeSet<_> = request
        .additional_scopes
        .iter()
        .map(|scope| scope.value.as_str())
        .collect();
    let expected: BTreeSet<_> = config
        .requested_scopes
        .iter()
        .map(|scope| scope.value.as_str())
        .chain(additional.iter().copied())
        .collect();
    let resolved: BTreeSet<_> = authority
        .required_scopes
        .iter()
        .chain(&authority.optional_scopes)
        .map(|scope| scope.value.as_str())
        .collect();
    if additional.len() != request.additional_scopes.len()
        || additional.len() > 128
        || expected.contains("")
        || resolved.len() != authority.required_scopes.len() + authority.optional_scopes.len()
        || expected != resolved
    {
        return Err(ConsentError::ScopeNotAllowed);
    }
    Ok(())
}

impl<S, C, M, A, R> ConsentService<S, C, M, A, R>
where
    S: ConsentStore + Sync,
    C: ConsentCustody + Sync,
    M: ConsentMutationStore + Sync,
    A: ConsentAuthorizer + Sync,
    R: ConsentRedirect + Sync,
{
    /// Opens a fresh browser attempt for the existing Connection. Committed retries return current status without a redirect.
    pub async fn reconnect(
        &self,
        context: &ConsentContext,
        mut request: control_v1::ReconnectRequest,
        resolved: ResolvedReconnect,
    ) -> Result<StartConnectOutcome, ConsentError> {
        let action = ConsentAction::Reconnect;
        require_context(context)?;
        let target = ReconnectTarget::from_request(&request)?;
        let (request_id, issued_at, _) = self.mutation_parts(
            request
                .mutation
                .as_option()
                .ok_or_else(|| invalid("mutation is required"))?,
        )?;
        self.authorizer.authorize(context, action, &target.parent, None)?;
        let (connection, revision) = self.load_reconnect_connection(&target).await?;
        let owner = connection.owner.as_option().ok_or(ConsentError::ResourceNotAvailable)?;
        self.authorizer
            .authorize(context, action, &target.parent, Some(owner))?;
        let key = ConsentMutationKey::new(context, action, &target.parent, &request_id);
        let command_id = self.command_id(&key, &request_id)?;
        let attempt_id = types::AuthorizationAttemptId {
            value: Self::stable_id(&key, b"connector.authorization_attempt.v1"),
        };
        request.additional_scopes.sort_by(|a, b| a.value.cmp(&b.value));
        let digest = Self::intent_digest(&request)?;

        let existing = self.mutations.load(&key).await.map_err(unavailable)?;
        let (gate, begin) = if let Some(record) = existing {
            match self
                .resume_reconnect(
                    context,
                    &target,
                    &key,
                    record,
                    &request,
                    &connection,
                    &resolved,
                    &attempt_id,
                    digest,
                    command_id,
                )
                .await?
            {
                ReconnectResume::Replay(bytes) => (MutationGate::Replay(bytes), None),
                ReconnectResume::Recovered(revision) => (MutationGate::Recovered(revision), None),
                ReconnectResume::Execute(permit, begin) => (MutationGate::Execute(permit), Some(*begin)),
            }
        } else {
            if revision != target.revision {
                return Err(ConsentError::RevisionConflict);
            }
            let expires_at = Timestamp {
                seconds: self.now().saturating_add(600),
                ..Default::default()
            };
            let begin = target.begin_request(&request, &connection, resolved, &attempt_id, expires_at)?;
            let gate = self
                .begin_mutation(
                    &key,
                    action,
                    &key.parent,
                    &attempt_id.value,
                    &target.connection.value,
                    digest,
                    command_id,
                    issued_at,
                )
                .await?;
            (gate, Some(begin))
        };

        match gate {
            MutationGate::Replay(bytes) => self.replay_reconnect(&target, &attempt_id, &bytes).await,
            MutationGate::Recovered(_) => {
                let (attempt, revision) = self.load_reconnect_attempt(&target, &attempt_id).await?;
                let consent = self.consent_start(
                    action,
                    &request_id,
                    &target.parent,
                    &target.connection,
                    &attempt_id,
                    self.reconnect_status(&attempt, revision)?,
                );
                let record = self
                    .mutations
                    .load(&key)
                    .await
                    .map_err(unavailable)?
                    .ok_or(ConsentError::OutcomeUnknown)?;
                if record.claim.phase == ConsentMutationPhase::Committed {
                    let response = record.claim.response.ok_or(ConsentError::OutcomeUnknown)?;
                    return self.replay_reconnect(&target, &attempt_id, &response).await;
                }
                self.finish_mutation(
                    MutationPermit {
                        key,
                        claim: record.claim,
                        revision: record.revision,
                    },
                    consent.encode_to_vec(),
                )
                .await?;
                Ok(StartConnectOutcome { consent, replay: true })
            }
            MutationGate::Execute(permit) => {
                let begin = begin.ok_or_else(|| invalid("reconnect preparation is required"))?;
                let result = self
                    .execute_reconnect(context, &target, &attempt_id, command_id, begin, &permit)
                    .await;
                match result {
                    Ok((attempt, revision, redirect)) => {
                        let mut consent = self.consent_start(
                            action,
                            &request_id,
                            &target.parent,
                            &target.connection,
                            &attempt_id,
                            self.reconnect_status(&attempt, revision)?,
                        );
                        self.finish_mutation(*permit, consent.encode_to_vec()).await?;
                        consent.redirect = redirect.into();
                        Ok(StartConnectOutcome { consent, replay: false })
                    }
                    Err(error) => {
                        if error == ConsentError::AttemptInProgress {
                            self.mark_unsettled(&permit, ConsentMutationPhase::AttemptInProgress)
                                .await;
                        } else {
                            self.mark_outcome_unknown(&permit).await;
                        }
                        Err(error)
                    }
                }
            }
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "recovery binds the request, connection, and durable claim"
    )]
    async fn resume_reconnect(
        &self,
        context: &ConsentContext,
        target: &ReconnectTarget,
        key: &ConsentMutationKey,
        record: ConsentMutation,
        request: &control_v1::ReconnectRequest,
        connection: &Connection,
        resolved: &ResolvedReconnect,
        attempt_id: &types::AuthorizationAttemptId,
        digest: [u8; 32],
        command_id: CommandId,
    ) -> Result<ReconnectResume, ConsentError> {
        let action = ConsentAction::Reconnect;
        if !record
            .claim
            .matches(action, &key.parent, &attempt_id.value, digest, command_id)
        {
            return Err(ConsentError::IdempotencyConflict);
        }
        if record.claim.phase == ConsentMutationPhase::Committed {
            return record
                .claim
                .response
                .clone()
                .map(ReconnectResume::Replay)
                .ok_or_else(|| internal("committed reconnect has no response"));
        }
        if record.claim.phase == ConsentMutationPhase::AttemptInProgress {
            return Err(ConsentError::AttemptInProgress);
        }
        if let Some(revision) = self
            .store
            .recover_attempt_command(&target.parent, &attempt_id.value, command_id)
            .await
            .map_err(unavailable)?
        {
            return Ok(ReconnectResume::Recovered(revision));
        }

        // No attempt genesis exists for this exact command. Recover the
        // connection-level reservation only from durable preparation evidence.
        let now = self.now();
        let mut claim = record.claim.clone();
        claim.phase = ConsentMutationPhase::Claimed;
        claim.response = None;
        // Preparation belongs to the abandoned execution. The recovered
        // execution starts from a clean capsule state and keeps any cleanup
        // obligation recorded above.
        claim.capsule = None;
        claim.released = false;
        let slot_key = Self::reconnect_slot_key(context, target);
        let slot = self.mutations.load(&slot_key).await.map_err(unavailable)?;
        let mut reclaim = None;
        match &slot {
            None => {}
            Some(held) if held.claim.released => {}
            Some(held)
                if held
                    .claim
                    .matches(action, &key.parent, &attempt_id.value, digest, command_id) =>
            {
                match held
                    .claim
                    .capsule
                    .clone()
                    .unwrap_or(ConsentCapsulePreparation::NotStarted)
                {
                    ConsentCapsulePreparation::NotStarted => {}
                    ConsentCapsulePreparation::Opening { expires_at } if now < expires_at => {
                        self.mark_outcome_unknown(&MutationPermit {
                            key: key.clone(),
                            claim: record.claim.clone(),
                            revision: record.revision,
                        })
                        .await;
                        return Err(ConsentError::OutcomeUnknown);
                    }
                    ConsentCapsulePreparation::Opening { expires_at } => {
                        claim.cleanup = Some(ConsentCapsuleCleanup {
                            capsule_ref: None,
                            not_before: expires_at,
                        });
                        reclaim = Some(held.clone());
                    }
                    ConsentCapsulePreparation::Opened {
                        capsule_ref,
                        expires_at,
                    } => {
                        claim.cleanup = Some(ConsentCapsuleCleanup {
                            capsule_ref: Some(capsule_ref),
                            not_before: expires_at,
                        });
                        reclaim = Some(held.clone());
                    }
                }
            }
            Some(held) => {
                let (state, _) = self
                    .store
                    .load_attempt(&target.parent, &held.claim.target)
                    .await
                    .map_err(unavailable)?;
                let Some(existing) = state.present() else {
                    return Err(ConsentError::AttemptInProgress);
                };
                if existing
                    .target
                    .as_option()
                    .and_then(|target| target.connection_id.as_option())
                    != Some(&target.connection)
                    || existing.resource_parent.as_option() != Some(&target.parent)
                    || !terminal(state.phase())
                {
                    return Err(ConsentError::AttemptInProgress);
                }
            }
        }

        // The cleanup obligation must be durable before the slot is released;
        // another operator may otherwise take the released slot and erase it.
        if !self
            .mutations
            .compare_and_swap(key, record.revision, &claim)
            .await
            .map_err(unavailable)?
        {
            return Err(ConsentError::AttemptInProgress);
        }
        let permit_revision = record.revision.saturating_add(1);

        match slot {
            None => match self.mutations.create(&slot_key, &claim).await.map_err(unavailable)? {
                ConsentMutationCreate::Created(_) => {}
                ConsentMutationCreate::AlreadyExists => return Err(ConsentError::AttemptInProgress),
            },
            Some(held) if held.claim.released => {
                if !self
                    .mutations
                    .compare_and_swap(&slot_key, held.revision, &claim)
                    .await
                    .map_err(unavailable)?
                {
                    return Err(ConsentError::AttemptInProgress);
                }
            }
            Some(held)
                if held
                    .claim
                    .matches(action, &key.parent, &attempt_id.value, digest, command_id) =>
            {
                if reclaim.is_some() {
                    self.release_and_reclaim_slot(&slot_key, &held, &claim).await?;
                }
            }
            Some(held) => {
                if !self
                    .mutations
                    .compare_and_swap(&slot_key, held.revision, &claim)
                    .await
                    .map_err(unavailable)?
                {
                    return Err(ConsentError::AttemptInProgress);
                }
            }
        }

        let permit = MutationPermit {
            key: key.clone(),
            claim,
            revision: permit_revision,
        };
        let expires_at = Timestamp {
            seconds: now.saturating_add(600),
            ..Default::default()
        };
        let begin = target.begin_request(request, connection, resolved.clone(), attempt_id, expires_at)?;
        Ok(ReconnectResume::Execute(Box::new(permit), Box::new(begin)))
    }

    async fn release_and_reclaim_slot(
        &self,
        slot_key: &ConsentMutationKey,
        held: &ConsentMutation,
        claim: &ConsentMutationClaim,
    ) -> Result<(), ConsentError> {
        let mut released = held.claim.clone();
        released.released = true;
        released.cleanup = claim.cleanup.clone();
        if !self
            .mutations
            .compare_and_swap(slot_key, held.revision, &released)
            .await
            .map_err(unavailable)?
        {
            return Err(ConsentError::AttemptInProgress);
        }
        let current = self
            .mutations
            .load(slot_key)
            .await
            .map_err(unavailable)?
            .ok_or(ConsentError::OutcomeUnknown)?;
        if !self
            .mutations
            .compare_and_swap(slot_key, current.revision, claim)
            .await
            .map_err(unavailable)?
        {
            return Err(ConsentError::AttemptInProgress);
        }
        Ok(())
    }

    async fn replay_reconnect(
        &self,
        target: &ReconnectTarget,
        attempt_id: &types::AuthorizationAttemptId,
        bytes: &[u8],
    ) -> Result<StartConnectOutcome, ConsentError> {
        let mut consent = control_v1::ConsentStart::decode_from_slice(bytes).map_err(internal)?;
        let (attempt, revision) = self.load_reconnect_attempt(target, attempt_id).await?;
        consent.status = self.reconnect_status(&attempt, revision)?.into();
        consent.redirect = Default::default();
        Ok(StartConnectOutcome { consent, replay: true })
    }

    /// Reads a consent receipt after authorizing the exact project and, once
    /// the attempt exists, its owner. Pending and uncertain claims return their
    /// durable phase so a caller can poll instead of repeating the mutation.
    pub async fn get_consent_receipt(
        &self,
        context: &ConsentContext,
        action: ConsentAction,
        parent: &types::ProjectResourceParent,
        request_id: &str,
    ) -> Result<Option<control_v1::ControlRequestRecord>, ConsentError> {
        require_context(context)?;
        require_project(parent)?;
        self.authorizer.authorize(context, action, parent, None)?;
        let key = ConsentMutationKey::new(context, action, parent, request_id);
        let command_id = self.command_id(&key, request_id)?;
        let Some(record) = self.mutations.load(&key).await.map_err(unavailable)? else {
            return Ok(None);
        };
        let claim = record.claim;
        if !claim.matches(action, &key.parent, &claim.target, claim.intent_digest, command_id) {
            return Err(ConsentError::IdempotencyConflict);
        }
        let (state, _) = self
            .store
            .load_attempt(parent, &claim.target)
            .await
            .map_err(unavailable)?;
        let attempt = state.present();
        if let Some(attempt) = attempt {
            if attempt.resource_parent.as_option() != Some(parent)
                || attempt.attempt_id.as_option().map(|id| id.value.as_str()) != Some(claim.target.as_str())
            {
                return Err(ConsentError::ResourceNotAvailable);
            }
            let owner = attempt
                .target
                .as_option()
                .and_then(|target| target.owner.as_option())
                .ok_or(ConsentError::ResourceNotAvailable)?;
            self.authorizer.authorize(context, action, parent, Some(owner))?;
        }
        if claim.phase != ConsentMutationPhase::Committed {
            let connection_id = claim
                .connection_id
                .clone()
                .or_else(|| {
                    attempt
                        .and_then(|attempt| attempt.target.as_option())
                        .and_then(|target| target.connection_id.as_option())
                        .map(|id| id.value.clone())
                })
                .ok_or(ConsentError::ResourceNotAvailable)?;
            let phase = match claim.phase {
                ConsentMutationPhase::Claimed => control_v1::ControlRequestPhase::Accepted,
                ConsentMutationPhase::OutcomeUnknown | ConsentMutationPhase::AttemptInProgress => {
                    control_v1::ControlRequestPhase::OutcomeUnknown
                }
                ConsentMutationPhase::Committed => unreachable!(),
            };
            return Ok(Some(control_v1::ControlRequestRecord {
                request_id: control_v1::ControlRequestId {
                    value: request_id.to_owned(),
                }
                .into(),
                action: action.control_action().into(),
                phase: phase.into(),
                connection: resources_v1::ConnectionResourceName {
                    resource_parent: parent.clone().into(),
                    connection_id: types::ConnectionId { value: connection_id }.into(),
                }
                .into(),
                authorization_attempt: Some(resources_v1::AuthorizationAttemptResourceName {
                    resource_parent: parent.clone().into(),
                    attempt_id: types::AuthorizationAttemptId {
                        value: claim.target.clone(),
                    }
                    .into(),
                })
                .into(),
                accepted_at: Timestamp {
                    seconds: if claim.accepted_at > 0 {
                        claim.accepted_at
                    } else {
                        self.now()
                    },
                    ..Default::default()
                }
                .into(),
                failure: Default::default(),
                resource_parent: parent.clone().into(),
            }));
        }
        let bytes = claim
            .response
            .ok_or_else(|| invalid("stored consent response is missing"))?;
        let receipt = match action {
            ConsentAction::StartConnect | ConsentAction::Reconnect => {
                control_v1::ConsentStart::decode_from_slice(&bytes)
                    .map_err(internal)?
                    .receipt
                    .into_option()
            }
            ConsentAction::CancelConnect => control_v1::CancelConnectResponse::decode_from_slice(&bytes)
                .map_err(internal)?
                .receipt
                .into_option(),
        }
        .ok_or_else(|| invalid("stored consent receipt is missing"))?;
        let attempt = attempt.ok_or(ConsentError::ResourceNotAvailable)?;
        if receipt.request_id.as_option().map(|id| id.value.as_str()) != Some(request_id)
            || receipt.action.as_known() != Some(action.control_action())
            || receipt.resource_parent.as_option() != Some(parent)
            || receipt
                .authorization_attempt
                .as_option()
                .and_then(|name| name.attempt_id.as_option())
                .map(|id| id.value.as_str())
                != Some(claim.target.as_str())
            || receipt
                .connection
                .as_option()
                .and_then(|name| name.connection_id.as_option())
                != attempt
                    .target
                    .as_option()
                    .and_then(|target| target.connection_id.as_option())
        {
            return Err(ConsentError::IdempotencyConflict);
        }
        Ok(Some(receipt))
    }

    async fn execute_reconnect(
        &self,
        context: &ConsentContext,
        target: &ReconnectTarget,
        attempt_id: &types::AuthorizationAttemptId,
        command_id: CommandId,
        mut begin: BeginAuthorization,
        permit: &MutationPermit,
    ) -> Result<
        (
            state_v1::AuthorizationAttempt,
            u64,
            Option<control_v1::BrowserAuthorizationRedirect>,
        ),
        ConsentError,
    > {
        let (connection, revision) = self.load_reconnect_connection(target).await?;
        if revision != target.revision {
            return Err(ConsentError::RevisionConflict);
        }
        if let Some(previous_attempt) = connection
            .authorization
            .as_option()
            .and_then(|authorization| authorization.attempt_id.as_option())
        {
            let (state, _) = self
                .store
                .load_attempt(&target.parent, &previous_attempt.value)
                .await
                .map_err(unavailable)?;
            if !terminal(state.phase()) {
                return Err(ConsentError::AttemptInProgress);
            }
        }
        self.reserve_reconnect_slot(context, target, permit).await?;
        self.begin_reconnect_capsule(
            context,
            target,
            permit,
            begin
                .0
                .expires_at
                .as_option()
                .map(|expires_at| expires_at.seconds)
                .unwrap_or_default(),
        )
        .await?;
        let capsule = self
            .custody
            .open_capsule(exchange_v1::OpenTransactionCapsuleRequest {
                attempt_ref: types::AuthorizationAttemptRef {
                    attempt_id: attempt_id.clone().into(),
                    resource_parent: target.parent.clone().into(),
                }
                .into(),
                expires_at: begin.0.expires_at.clone(),
            })
            .await
            .map_err(|error| ConsentError::Custody(error.to_string()))?;
        let capsule_ref = capsule
            .capsule_ref
            .as_option()
            .filter(|value| value.id.len() == 43)
            .cloned()
            .ok_or_else(|| ConsentError::Custody("custody returned an invalid capsule reference".to_owned()))?;
        if capsule.code_challenge_method != "S256"
            || capsule.code_challenge.len() != 43
            || !capsule
                .code_challenge
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(ConsentError::Custody(
                "custody returned an invalid PKCE challenge".to_owned(),
            ));
        }
        self.record_reconnect_capsule(
            context,
            target,
            permit,
            &capsule_ref.id,
            begin
                .0
                .expires_at
                .as_option()
                .map(|expires_at| expires_at.seconds)
                .unwrap_or_default(),
        )
        .await?;
        let (_, revision) = self.load_reconnect_connection(target).await?;
        if revision != target.revision {
            return Err(ConsentError::RevisionConflict);
        }
        begin.0.capsule_ref = capsule_ref.into();
        self.store.begin_attempt(command_id, begin).await.map_err(unavailable)?;
        let (attempt, revision) = self.load_reconnect_attempt(target, attempt_id).await?;
        if attempt.phase.as_known() != Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent) {
            return Ok((attempt, revision, None));
        }
        let redirect = self
            .redirects
            .redirect(&attempt, &capsule)
            .await
            .map_err(|error| ConsentError::AuthorizationUnavailable(error.to_string()))?;
        if redirect.expires_at != attempt.expires_at {
            return Err(ConsentError::AuthorizationUnavailable(
                "redirect expiry does not match the attempt".to_owned(),
            ));
        }
        let (current, current_revision) = self.load_reconnect_attempt(target, attempt_id).await?;
        let redirect = (current_revision == revision).then_some(redirect);
        Ok((current, current_revision, redirect))
    }

    async fn reserve_reconnect_slot(
        &self,
        context: &ConsentContext,
        target: &ReconnectTarget,
        permit: &MutationPermit,
    ) -> Result<(), ConsentError> {
        let slot = Self::reconnect_slot_key(context, target);
        for _ in 0..4 {
            let Some(held) = self.mutations.load(&slot).await.map_err(unavailable)? else {
                match self.mutations.create(&slot, &permit.claim).await.map_err(unavailable)? {
                    ConsentMutationCreate::Created(_) => return Ok(()),
                    ConsentMutationCreate::AlreadyExists => continue,
                }
            };
            if held.claim.released {
                if self
                    .mutations
                    .compare_and_swap(&slot, held.revision, &permit.claim)
                    .await
                    .map_err(unavailable)?
                {
                    return Ok(());
                }
                continue;
            }
            if held.claim.matches(
                permit.claim.action,
                &permit.claim.parent,
                &permit.claim.target,
                permit.claim.intent_digest,
                CommandId::from_str(&permit.claim.command_id).map_err(internal)?,
            ) {
                return Ok(());
            }
            let (state, _) = self
                .store
                .load_attempt(&target.parent, &held.claim.target)
                .await
                .map_err(unavailable)?;
            let existing = state.present().ok_or(ConsentError::AttemptInProgress)?;
            if existing
                .target
                .as_option()
                .and_then(|target| target.connection_id.as_option())
                != Some(&target.connection)
                || existing.resource_parent.as_option() != Some(&target.parent)
                || !terminal(state.phase())
            {
                return Err(ConsentError::AttemptInProgress);
            }
            if self
                .mutations
                .compare_and_swap(&slot, held.revision, &permit.claim)
                .await
                .map_err(unavailable)?
            {
                return Ok(());
            }
        }
        Err(ConsentError::AttemptInProgress)
    }

    async fn begin_reconnect_capsule(
        &self,
        context: &ConsentContext,
        target: &ReconnectTarget,
        permit: &MutationPermit,
        expires_at: i64,
    ) -> Result<(), ConsentError> {
        let slot = Self::reconnect_slot_key(context, target);
        let Some(held) = self.mutations.load(&slot).await.map_err(unavailable)? else {
            return Err(ConsentError::AttemptInProgress);
        };
        if held.claim.released
            || held.claim.capsule.is_some()
            || !held.claim.matches(
                permit.claim.action,
                &permit.claim.parent,
                &permit.claim.target,
                permit.claim.intent_digest,
                CommandId::from_str(&permit.claim.command_id).map_err(internal)?,
            )
        {
            return Err(ConsentError::AttemptInProgress);
        }
        let mut opening = held.claim.clone();
        opening.capsule = Some(ConsentCapsulePreparation::Opening { expires_at });
        if self
            .mutations
            .compare_and_swap(&slot, held.revision, &opening)
            .await
            .map_err(unavailable)?
        {
            return Ok(());
        }
        Err(ConsentError::AttemptInProgress)
    }

    async fn record_reconnect_capsule(
        &self,
        context: &ConsentContext,
        target: &ReconnectTarget,
        permit: &MutationPermit,
        capsule_ref: &str,
        expires_at: i64,
    ) -> Result<(), ConsentError> {
        let slot = Self::reconnect_slot_key(context, target);
        let Some(held) = self.mutations.load(&slot).await.map_err(unavailable)? else {
            return Err(ConsentError::AttemptInProgress);
        };
        if held.claim.released
            || !held.claim.matches(
                permit.claim.action,
                &permit.claim.parent,
                &permit.claim.target,
                permit.claim.intent_digest,
                CommandId::from_str(&permit.claim.command_id).map_err(internal)?,
            )
        {
            return Err(ConsentError::AttemptInProgress);
        }
        let mut opened = held.claim.clone();
        opened.capsule = Some(ConsentCapsulePreparation::Opened {
            capsule_ref: capsule_ref.to_owned(),
            expires_at,
        });
        if self
            .mutations
            .compare_and_swap(&slot, held.revision, &opened)
            .await
            .map_err(unavailable)?
        {
            return Ok(());
        }
        Err(ConsentError::AttemptInProgress)
    }

    fn reconnect_slot_key(context: &ConsentContext, target: &ReconnectTarget) -> ConsentMutationKey {
        ConsentMutationKey {
            tenant: context.tenant.clone(),
            // The slot spans operators. Public receipt keys always carry a principal.
            principal: String::new(),
            action: ConsentAction::Reconnect,
            parent: target
                .parent
                .project_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default(),
            request_id: target.connection.value.clone(),
        }
    }

    async fn load_reconnect_connection(&self, target: &ReconnectTarget) -> Result<(Connection, u64), ConsentError> {
        let (connection, revision) = self
            .store
            .load_connection(&target.parent, &target.connection.value)
            .await
            .map_err(unavailable)?
            .ok_or(ConsentError::ResourceNotAvailable)?;
        target.verify_loaded(&connection)?;
        Ok((connection, revision))
    }

    async fn load_reconnect_attempt(
        &self,
        target: &ReconnectTarget,
        attempt_id: &types::AuthorizationAttemptId,
    ) -> Result<(state_v1::AuthorizationAttempt, u64), ConsentError> {
        let (state, revision) = self
            .store
            .load_attempt(&target.parent, &attempt_id.value)
            .await
            .map_err(unavailable)?;
        let attempt = state.present().ok_or(ConsentError::ResourceNotAvailable)?;
        if attempt.attempt_id.as_option() != Some(attempt_id)
            || attempt.resource_parent.as_option() != Some(&target.parent)
            || attempt.target.as_option().is_none_or(|value| {
                value.reconnect.as_option().is_none() || value.connection_id.as_option() != Some(&target.connection)
            })
        {
            return Err(ConsentError::ResourceNotAvailable);
        }
        Ok((attempt.clone(), revision.ok_or(ConsentError::ResourceNotAvailable)?))
    }

    fn reconnect_status(
        &self,
        attempt: &state_v1::AuthorizationAttempt,
        revision: u64,
    ) -> Result<control_v1::AuthorizationStatus, ConsentError> {
        authorization_status(
            attempt,
            revision,
            Timestamp {
                seconds: self.now(),
                ..Default::default()
            },
        )
        .ok_or_else(|| ConsentError::Internal("invalid reconnect attempt".to_owned()))
    }
}

enum ReconnectResume {
    Replay(Vec<u8>),
    Recovered(u64),
    Execute(Box<MutationPermit>, Box<BeginAuthorization>),
}

fn terminal(phase: Option<attempts_v1::AuthorizationAttemptPhase>) -> bool {
    use attempts_v1::AuthorizationAttemptPhase as Phase;
    matches!(
        phase,
        Some(Phase::Cancelled | Phase::Completed | Phase::Expired | Phase::Failed)
    )
}

fn require_context(context: &ConsentContext) -> Result<(), ConsentError> {
    if context.tenant.is_empty() || context.principal.is_empty() {
        return Err(ConsentError::PermissionDenied);
    }
    Ok(())
}

fn require_project(parent: &types::ProjectResourceParent) -> Result<(), ConsentError> {
    if parent.project_id.as_option().is_none_or(|id| id.value.is_empty()) {
        return Err(invalid("project id is required"));
    }
    Ok(())
}

fn invalid(message: &str) -> ConsentError {
    ConsentError::InvalidArgument(message.to_owned())
}

fn unavailable(error: impl std::fmt::Display) -> ConsentError {
    ConsentError::Unavailable(error.to_string())
}

fn internal(error: impl std::fmt::Display) -> ConsentError {
    ConsentError::Internal(error.to_string())
}
