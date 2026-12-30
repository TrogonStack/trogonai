use crate::{
    attachment_input::attachment,
    constants::{MAX_BATCH_ID_BYTES, MAX_TIMESTAMP_NANOS},
    content_binding::ContentBinding,
    content_ports::{ContentOpen, ContentSeal},
    identity_ports::MessageIdGenerator,
    message_text::MessageText,
    peer_access::PeerAccess,
    peer_application::{ApplicationResult, PeerApplication},
    peer_application_error::PeerApplicationError,
    peer_clock::PeerClock,
    peer_operation::PeerOperation,
    scoped_peer_history::ScopedPeerHistory,
    scoped_peer_store::ScopedPeerStore,
};
use buffa::MessageField;
use trogon_decider_runtime::{CommandAuthorizer, CommandError, StreamAppend, StreamRead};
use trogon_peer::{
    AttachmentRef, BatchId, CollaborationRef, IdempotencyKey, MessageError, MessageId, PeerId, PrivateRoleTarget,
    SendMessage, TrustedPeerOwner,
};
use trogon_peer_context::PeerContext;
use trogonai_proto::{convert::timestamp_from_datetime, peers::v1alpha1 as proto};

struct RenderAdmission<'a> {
    reference: &'a AttachmentRef,
    recipient: &'a PeerId,
    collaboration: &'a CollaborationRef,
    text: &'a MessageText,
    message_id: &'a MessageId,
    key: &'a IdempotencyKey,
    sender: &'a ScopedPeerHistory,
}

struct SealedAcceptance {
    reference: AttachmentRef,
    key: IdempotencyKey,
    message_id: MessageId,
    recipient: PeerId,
    collaboration: CollaborationRef,
    binding: ContentBinding,
    retry: Option<(u32, trogon_peer::ContentSemanticFingerprint)>,
    reply: Option<MessageId>,
    private_role: Option<PrivateRoleTarget>,
    deadline_ms: Option<u64>,
}

impl<S, P, C, Content, Cache, Ids, Catalog> PeerApplication<S, P, C, Content, Cache, Ids, Catalog>
where
    S: StreamRead<PeerId> + StreamAppend<PeerId> + ScopedPeerStore,
    P: CommandAuthorizer<PeerAccess> + CommandAuthorizer<SendMessage> + Send + Sync,
    C: PeerClock,
    Content: ContentSeal,
    Ids: MessageIdGenerator,
{
    pub async fn send(
        &self,
        owner: &TrustedPeerOwner,
        request: proto::SendRequest,
    ) -> ApplicationResult<proto::SendResponse, S> {
        if request.private_role.is_set() || request.queue_for_seconds.is_some() {
            return Err(PeerApplicationError::Input);
        }
        let recipient = PeerId::parse(
            request
                .recipient_peer_id
                .as_deref()
                .ok_or(PeerApplicationError::Input)?,
        )?;
        self.send_authorized(owner, request, recipient, None).await
    }

    pub async fn send_to_role(
        &self,
        owner: &TrustedPeerOwner,
        request: proto::SendRequest,
        recipient: PeerId,
    ) -> ApplicationResult<proto::SendResponse, S> {
        let private_role = Self::role_send_target(&request)?;
        self.send_authorized(owner, request, recipient, Some(private_role))
            .await
    }

    /// Seal role-send content for a later authenticated Team-host delivery.
    /// Callers must not expose the returned binding to an RPC client.
    pub async fn seal_pending_role(
        &self,
        owner: &TrustedPeerOwner,
        request: &proto::SendRequest,
    ) -> ApplicationResult<ContentBinding, S> {
        let _private_role = Self::role_send_target(request)?;
        let reference = attachment(request.attachment_ref.as_option().ok_or(PeerApplicationError::Input)?)?;
        let key = IdempotencyKey::new(request.idempotency_key.clone().ok_or(PeerApplicationError::Input)?)?;
        let text = MessageText::new(request.text.clone().ok_or(PeerApplicationError::Input)?)?;
        let scope = self.authorize(owner, reference.peer_id(), PeerOperation::Send)?;
        let sender = self.load(owner, reference.peer_id()).await?;
        self.live(owner, &reference, &sender)?;
        if sender.accepted(&key).is_none() {
            sender.require_capacity()?;
        }
        let binding = self.content.seal_for_send(&scope, &key, &text).await?;
        Self::binding_matches_owner_text(owner, &binding, &text)?;
        let sender = self.load(owner, reference.peer_id()).await?;
        self.live(owner, &reference, &sender)?;
        Ok(binding)
    }

    async fn send_authorized(
        &self,
        owner: &TrustedPeerOwner,
        request: proto::SendRequest,
        recipient: PeerId,
        private_role: Option<PrivateRoleTarget>,
    ) -> ApplicationResult<proto::SendResponse, S> {
        let reference = attachment(request.attachment_ref.as_option().ok_or(PeerApplicationError::Input)?)?;
        let key = IdempotencyKey::new(request.idempotency_key.ok_or(PeerApplicationError::Input)?)?;
        let text = MessageText::new(request.text.ok_or(PeerApplicationError::Input)?)?;
        let reply = request.reply_to_message_id.map(MessageId::new).transpose()?;
        let (scope, collaboration, sender) = self
            .authorize_live_send_route(owner, &reference, &recipient, &key)
            .await?;
        let message_id = self.ids.message_id()?;
        self.admit_new_send_render(RenderAdmission {
            reference: &reference,
            recipient: &recipient,
            collaboration: &collaboration,
            text: &text,
            message_id: &message_id,
            key: &key,
            sender: &sender,
        })?;
        let (binding, retry) = if let Some(accepted) = sender.accepted(&key)
            && let Some(fingerprint) = self.content.retry_fingerprint(&scope, &text)?
        {
            // A fresh command evaluation still checks the live attachment,
            // destination, reply and role. Only its original receipt can win.
            let binding = ContentBinding::from_content(accepted.tenant().clone(), accepted.content().clone());
            let size = u32::try_from(text.as_str().len()).map_err(|_| PeerApplicationError::Input)?;
            (binding, Some((size, fingerprint)))
        } else {
            let binding = self.content.seal_for_send(&scope, &key, &text).await?;
            Self::binding_matches_owner_text(owner, &binding, &text)?;
            (binding, None)
        };
        self.accept_sealed_send(
            owner,
            SealedAcceptance {
                reference,
                key,
                message_id,
                recipient,
                collaboration,
                binding,
                retry,
                reply,
                private_role,
                deadline_ms: None,
            },
        )
        .await
    }
}

impl<S, P, C, Content, Cache, Ids, Catalog> PeerApplication<S, P, C, Content, Cache, Ids, Catalog>
where
    S: StreamRead<PeerId> + StreamAppend<PeerId> + ScopedPeerStore,
    P: CommandAuthorizer<PeerAccess> + CommandAuthorizer<SendMessage> + Send + Sync,
    C: PeerClock,
    Content: ContentOpen,
    Ids: MessageIdGenerator,
{
    /// Accept a previously sealed role-send binding for an authenticated Team host.
    /// The binding is an internal host value; RPC callers must not supply one.
    pub async fn send_sealed_to_role(
        &self,
        owner: &TrustedPeerOwner,
        request: proto::SendRequest,
        recipient: PeerId,
        binding: ContentBinding,
        deadline_ms: u64,
    ) -> ApplicationResult<proto::SendResponse, S> {
        if request.text.is_some() {
            return Err(PeerApplicationError::Input);
        }
        let private_role = Self::role_send_target(&request)?;
        let reference = attachment(request.attachment_ref.as_option().ok_or(PeerApplicationError::Input)?)?;
        let key = IdempotencyKey::new(request.idempotency_key.ok_or(PeerApplicationError::Input)?)?;
        let (scope, collaboration, sender) = self
            .authorize_live_send_route(owner, &reference, &recipient, &key)
            .await?;
        let text = self
            .content
            .open(&scope, &binding)
            .await?
            .ok_or(PeerApplicationError::Scope)?;
        Self::binding_matches_owner_text(owner, &binding, &text)?;
        let message_id = self.ids.message_id()?;
        self.admit_new_send_render(RenderAdmission {
            reference: &reference,
            recipient: &recipient,
            collaboration: &collaboration,
            text: &text,
            message_id: &message_id,
            key: &key,
            sender: &sender,
        })?;
        self.accept_sealed_send(
            owner,
            SealedAcceptance {
                reference,
                key,
                message_id,
                recipient,
                collaboration,
                binding,
                retry: None,
                reply: None,
                private_role: Some(private_role),
                deadline_ms: Some(deadline_ms),
            },
        )
        .await
    }
}

impl<S, P, C, Content, Cache, Ids, Catalog> PeerApplication<S, P, C, Content, Cache, Ids, Catalog>
where
    S: StreamRead<PeerId> + StreamAppend<PeerId> + ScopedPeerStore,
    P: CommandAuthorizer<PeerAccess> + CommandAuthorizer<SendMessage> + Send + Sync,
    C: PeerClock,
    Ids: MessageIdGenerator,
{
    fn role_send_target(request: &proto::SendRequest) -> ApplicationResult<PrivateRoleTarget, S> {
        if request.recipient_peer_id.is_some() || request.reply_to_message_id.is_some() {
            return Err(PeerApplicationError::Input);
        }
        Ok(PrivateRoleTarget::try_from(
            request
                .private_role
                .as_option()
                .ok_or(PeerApplicationError::Input)?
                .clone(),
        )?)
    }

    fn binding_matches_owner_text(
        owner: &TrustedPeerOwner,
        binding: &ContentBinding,
        text: &MessageText,
    ) -> ApplicationResult<(), S> {
        if binding.tenant() != owner.tenant() || binding.content().size() as usize != text.as_str().len() {
            return Err(PeerApplicationError::Scope);
        }
        Ok(())
    }

    async fn authorize_live_send_route(
        &self,
        owner: &TrustedPeerOwner,
        reference: &AttachmentRef,
        recipient: &PeerId,
        key: &IdempotencyKey,
    ) -> ApplicationResult<(PeerAccess, CollaborationRef, ScopedPeerHistory), S> {
        let scope = self.authorize(owner, reference.peer_id(), PeerOperation::Send)?;
        self.authorize(owner, recipient, PeerOperation::ReadPeer)?;
        let sender = self.load(owner, reference.peer_id()).await?;
        self.live(owner, reference, &sender)?;
        let collaboration = sender.collaboration().clone();
        let target = self.load(owner, recipient).await?;
        if target.collaboration() != &collaboration {
            return Err(PeerApplicationError::Scope);
        }
        // An accepted key still needs the Decider's semantic retry checks.
        // A new send cannot be delivered to an already full recipient.
        if sender.accepted(key).is_none() {
            sender.require_capacity()?;
            target.require_capacity()?;
        }
        Ok((scope, collaboration, sender))
    }

    fn admit_new_send_render(&self, admission: RenderAdmission<'_>) -> ApplicationResult<(), S> {
        if admission.sender.accepted(admission.key).is_some() {
            return Ok(());
        }
        let batch_id = BatchId::new("b".repeat(MAX_BATCH_ID_BYTES))?;
        let admission_time = self.clock.now();
        if admission_time.timestamp_subsec_nanos() >= 1_000_000_000 {
            return Err(PeerApplicationError::Evidence(trogon_peer::MessageError::InvalidState(
                trogon_peer::EvolveError::TimestampRange { field: "accepted_at" },
            )));
        }
        let mut admission_at = timestamp_from_datetime(&admission_time);
        admission_at.nanos = MAX_TIMESTAMP_NANOS;
        let batch = proto::PeerBatch {
            batch_id: Some(batch_id.as_str().to_owned()),
            message_ids: vec![admission.message_id.as_str().to_owned()],
            prepared_at: MessageField::some(admission_at.clone()),
            ..Default::default()
        };
        let message = proto::PreparedMessage {
            metadata: MessageField::some(proto::MessageMetadata {
                message_id: Some(admission.message_id.as_str().to_owned()),
                sender_peer_id: Some(admission.reference.peer_id().to_string()),
                recipient_peer_id: Some(admission.recipient.to_string()),
                collaboration_ref: Some(admission.collaboration.as_str().to_owned()),
                content_size_bytes: Some(admission.text.as_str().len() as u32),
                accepted_at: MessageField::some(admission_at),
                ..Default::default()
            }),
            text: Some(admission.text.as_str().to_owned()),
        };
        PeerContext::render(&batch, &[message])?;
        SendMessage::check_sender_limits(admission.sender, admission.text.as_str().len() as u32, admission_time)
            .map_err(|error| PeerApplicationError::Message(CommandError::Decide(error)))?;
        Ok(())
    }

    async fn accept_sealed_send(
        &self,
        owner: &TrustedPeerOwner,
        acceptance: SealedAcceptance,
    ) -> ApplicationResult<proto::SendResponse, S> {
        let sender = self.load(owner, acceptance.reference.peer_id()).await?;
        let authorized_at = self.live(owner, &acceptance.reference, &sender)?;
        let message = match self
            .execute_message_with_builder(owner, authorized_at, |accepted_at| {
                // Use the actual acceptance timestamp on every attempt, including
                // retries after a concurrent heartbeat or a slow vault read.
                if let Some(deadline) = acceptance.deadline_ms
                    && u64::try_from(accepted_at.timestamp_millis()).map_err(|_| PeerApplicationError::Scope)?
                        >= deadline
                {
                    return Err(PeerApplicationError::Scope);
                }
                let command = SendMessage::new(
                    owner.clone(),
                    acceptance.reference.clone(),
                    acceptance.key.clone(),
                    acceptance.message_id.clone(),
                    acceptance.recipient.clone(),
                    acceptance.collaboration.clone(),
                    acceptance.binding.content().clone(),
                    acceptance.reply.clone(),
                    accepted_at,
                );
                let command = match &acceptance.retry {
                    Some((size, fingerprint)) => command.with_retry_fingerprint(*size, fingerprint.clone()),
                    None => command,
                };
                Ok(match acceptance.private_role.clone() {
                    Some(role) => command.with_private_role(role),
                    None => command,
                })
            })
            .await
        {
            Ok(state) => state
                .outbox
                .iter()
                .find(|e| e.idempotency_key.as_deref() == Some(acceptance.key.as_str()))
                .and_then(|e| e.message.as_option())
                .cloned()
                .ok_or(PeerApplicationError::Scope)?,
            Err(PeerApplicationError::Message(CommandError::Decide(MessageError::AlreadyAccepted(entry)))) => {
                entry.message.as_option().cloned().ok_or(PeerApplicationError::Scope)?
            }
            Err(error) => return Err(error),
        };
        Ok(proto::SendResponse {
            queued_until_ms: None,
            message: MessageField::some(message),
        })
    }
}

impl<S, P, C, Content, Cache, Ids, Catalog> PeerApplication<S, P, C, Content, Cache, Ids, Catalog>
where
    S: StreamRead<PeerId> + StreamAppend<PeerId> + ScopedPeerStore,
    P: CommandAuthorizer<PeerAccess> + CommandAuthorizer<SendMessage> + Send + Sync,
    C: PeerClock,
    Content: ContentSeal,
    Ids: MessageIdGenerator,
{
    pub async fn status(
        &self,
        owner: &TrustedPeerOwner,
        request: proto::StatusRequest,
    ) -> ApplicationResult<proto::StatusResponse, S> {
        let reference = attachment(request.attachment_ref.as_option().ok_or(PeerApplicationError::Input)?)?;
        let key = IdempotencyKey::new(request.idempotency_key.ok_or(PeerApplicationError::Input)?)?;
        self.authorize(owner, reference.peer_id(), PeerOperation::Status)?;
        let state = self.load(owner, reference.peer_id()).await?;
        self.live(owner, &reference, &state)?;
        let evidence = state.accepted(&key).ok_or(MessageError::MessageNotFound)?;
        let recipient = evidence.recipient();
        self.authorize(owner, recipient, PeerOperation::ReadPeer)?;
        let target = self.load(owner, recipient).await?;
        if target.collaboration() != state.collaboration() {
            return Err(PeerApplicationError::Scope);
        }
        let receipt = target
            .dispositions
            .iter()
            .find(|r| r.message_id == evidence.metadata().message_id);
        let status = match receipt.and_then(|r| r.outcome).and_then(|v| v.as_known()) {
            Some(proto::PreparationOutcome::PREPARATION_OUTCOME_BATCH_PREPARED) => {
                if target
                    .retirement(
                        evidence
                            .metadata()
                            .message_id
                            .as_deref()
                            .ok_or(PeerApplicationError::Scope)?,
                    )
                    .is_some()
                {
                    proto::MessageStatus::MESSAGE_STATUS_CANCELLED
                } else if target
                    .batches
                    .iter()
                    .any(|b| receipt.is_some_and(|r| r.batch_id == b.batch_id) && b.acknowledged_at.is_set())
                {
                    proto::MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED
                } else {
                    proto::MessageStatus::MESSAGE_STATUS_BATCH_PREPARED
                }
            }
            Some(proto::PreparationOutcome::PREPARATION_OUTCOME_EXPIRED) => {
                proto::MessageStatus::MESSAGE_STATUS_EXPIRED
            }
            Some(proto::PreparationOutcome::PREPARATION_OUTCOME_UNAVAILABLE) => {
                proto::MessageStatus::MESSAGE_STATUS_UNAVAILABLE
            }
            Some(proto::PreparationOutcome::PREPARATION_OUTCOME_CANCELLED) => {
                proto::MessageStatus::MESSAGE_STATUS_CANCELLED
            }
            _ if target
                .inbox
                .iter()
                .any(|e| e.message.message_id == evidence.metadata().message_id) =>
            {
                proto::MessageStatus::MESSAGE_STATUS_INTAKE_RECORDED
            }
            _ => proto::MessageStatus::MESSAGE_STATUS_ACCEPTED,
        };
        let observed_at = self.clock.now();
        if !(-62_135_596_800..=253_402_300_799).contains(&observed_at.timestamp())
            || observed_at.timestamp_subsec_nanos() >= 1_000_000_000
        {
            return Err(PeerApplicationError::Evidence(trogon_peer::MessageError::InvalidState(
                trogon_peer::EvolveError::TimestampRange {
                    field: "status.observed_at",
                },
            )));
        }
        Ok(proto::StatusResponse {
            message: MessageField::some(evidence.metadata().clone()),
            status: Some(status.into()),
            observed_at: MessageField::some(timestamp_from_datetime(&observed_at)),
            request_batch: Default::default(),
            queued_until_ms: None,
            work_status: None,
            managed_reply_id: None,
            managed_reply_acknowledged: None,
            reserved_turns: None,
            turn_limit: None,
        })
    }
}
