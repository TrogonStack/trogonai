use crate::{
    attachment_input::attachment,
    constants::CONFLICT_RETRY_LIMIT,
    content_ports::ContentOpen,
    identity_ports::BatchIdGenerator,
    peer_access::PeerAccess,
    peer_application::{ApplicationResult, PeerApplication},
    peer_application_error::PeerApplicationError,
    peer_clock::PeerClock,
    peer_operation::PeerOperation,
    peer_port_error::PeerPortError,
    prepared_presentation::PreparedPresentation,
    presentation_key::PresentationKey,
    presentation_ports::{PresentationInsert, PresentationOrphan, PresentationRead},
    prompt_id::PromptId,
    reconciliation::binding,
    scoped_peer_store::ScopedPeerStore,
};
use buffa::MessageField;
use trogon_decider_runtime::{CommandAuthorizer, CommandError, StreamAppend, StreamRead};
use trogon_peer::PeerState;
use trogon_peer::{
    BatchId, IntakenMessage, MessageError, MessageId, PeerId, PrepareBatch, TrustedBatchPlan, TrustedPeerOwner,
};
use trogon_peer_context::{PeerContext, PeerContextError};
use trogonai_proto::{convert::timestamp_from_datetime, peers::v1alpha1 as proto};
impl<S, P, C, Content, Cache, Ids, Catalog> PeerApplication<S, P, C, Content, Cache, Ids, Catalog>
where
    S: StreamRead<PeerId> + StreamAppend<PeerId> + ScopedPeerStore,
    P: CommandAuthorizer<PeerAccess> + CommandAuthorizer<PrepareBatch> + Send + Sync,
    C: PeerClock,
    Content: ContentOpen,
    Cache: PresentationRead + PresentationInsert + PresentationOrphan,
    Ids: BatchIdGenerator,
{
    pub async fn prepare_batch(
        &self,
        owner: &TrustedPeerOwner,
        request: proto::PrepareBatchRequest,
    ) -> ApplicationResult<proto::PrepareBatchResponse, S> {
        if request.reserve_turn_for.is_some() {
            return Err(PeerApplicationError::Input);
        }
        let expected = request.expected_request_id.as_deref().map(MessageId::new).transpose()?;
        let mut retries_left = CONFLICT_RETRY_LIMIT.as_u32();
        loop {
            let reference = attachment(request.attachment_ref.as_option().ok_or(PeerApplicationError::Input)?)?;
            let _prompt = request
                .prompt_id
                .clone()
                .filter(|value| !value.is_empty())
                .map(PromptId::new)
                .transpose()?;
            let scope = self.authorize(owner, reference.peer_id(), PeerOperation::Prepare)?;
            let (state, candidate_position) = self.load_with_position(owner, reference.peer_id()).await?;
            self.live(owner, &reference, &state)?;
            if state.awaiting_human() {
                return Ok(retry_unavailable());
            }
            if let Some(batch) = state.batches.iter().find(|b| state.batch_pending(b)) {
                return self
                    .replay(owner, reference.peer_id(), &state, batch, expected.as_ref())
                    .await;
            }
            let now = self.clock.now();
            let mut eligible = Vec::new();
            for record in state.inbox_entries() {
                if !record.entry().disposition.is_set() && record.accepted_at() <= now && now < record.expires_at() {
                    eligible.push(record);
                }
            }
            eligible.sort_by_key(|record| record.entry().intake_ordinal);
            if let Some(expected) = &expected {
                // A claim constrains the FIFO head. Never skip an earlier request
                // whose controls the managed host checked before entering here.
                if !eligible
                    .first()
                    .is_some_and(|record| is_expected_non_reply(record, expected))
                {
                    return Ok(idle());
                }
                eligible.truncate(1);
            }
            if eligible.is_empty() {
                return Ok(idle());
            }
            if now.timestamp_subsec_nanos() >= 1_000_000_000 {
                return Err(PeerApplicationError::Evidence(MessageError::InvalidState(
                    trogon_peer::EvolveError::TimestampRange {
                        field: "batch.prepared_at",
                    },
                )));
            }
            state.require_capacity()?;
            let batch_id = self.ids.batch_id()?;
            let mut batch = proto::PeerBatch {
                batch_id: Some(batch_id.as_str().to_owned()),
                prepared_at: MessageField::some(timestamp_from_datetime(&now)),
                ..Default::default()
            };
            let mut messages = Vec::new();
            let mut selected: Vec<MessageId> = Vec::new();
            let mut frame = None;
            for record in eligible.into_iter().take(self.batch_size) {
                let metadata = record.metadata();
                let content = binding(owner, record.content());
                let Some(text) = self.content.open(&scope, &content).await? else {
                    if messages.is_empty() {
                        return Ok(retry_unavailable());
                    }
                    break;
                };
                if text.as_str().len() != content.content().size() as usize {
                    return Err(PeerApplicationError::Scope);
                }
                batch.message_ids.push(record.message_id().as_str().to_owned());
                selected.push(record.message_id().clone());
                messages.push(proto::PreparedMessage {
                    metadata: MessageField::some(metadata.clone()),
                    text: Some(text.as_str().to_owned()),
                });
                match PeerContext::render(&batch, &messages) {
                    Ok(rendered) => frame = Some(rendered),
                    Err(PeerContextError::ContractViolation) if messages.len() > 1 => {
                        messages.pop();
                        batch.message_ids.pop();
                        selected.pop();
                        break;
                    }
                    Err(error) => return Err(PeerApplicationError::Context(error)),
                }
            }
            let frame = frame.ok_or(PeerApplicationError::Scope)?;
            let plan = TrustedBatchPlan::from_renderer(selected, frame.as_str().len())?;
            let key = PresentationKey::new(owner.tenant().clone(), reference.peer_id().clone(), batch_id.clone());
            let record = PreparedPresentation::from_port(batch.clone(), messages, frame.as_str().to_owned());
            self.cache.insert(&key, &record).await?;
            let command = PrepareBatch::new(owner.clone(), reference.clone(), batch_id, plan, now);
            return match self.execute_message_once(owner, &command).await {
                Ok(winner) => {
                    let batch = winner
                        .batches
                        .iter()
                        .find(|b| winner.batch_pending(b))
                        .ok_or(PeerApplicationError::Scope)?;
                    self.replay(owner, reference.peer_id(), &winner, batch, expected.as_ref())
                        .await
                }
                Err(PeerApplicationError::Message(CommandError::Decide(MessageError::AlreadyPrepared(prepared)))) => {
                    let winning_key = PresentationKey::new(
                        owner.tenant().clone(),
                        reference.peer_id().clone(),
                        BatchId::new(prepared.batch_id.ok_or(PeerApplicationError::Scope)?)?,
                    );
                    if key != winning_key {
                        self.cache.orphan(&key).await?;
                    }
                    let winner = self.load(owner, reference.peer_id()).await?;
                    self.live(owner, &reference, &winner)?;
                    if winner.awaiting_human() {
                        return Ok(retry_unavailable());
                    }
                    let batch = winner
                        .batches
                        .iter()
                        .find(|b| winner.batch_pending(b))
                        .ok_or(PeerApplicationError::Scope)?;
                    self.replay(owner, reference.peer_id(), &winner, batch, expected.as_ref())
                        .await
                }
                Err(PeerApplicationError::Message(CommandError::Decide(MessageError::DeferPresentation))) => {
                    self.cache.orphan(&key).await?;
                    Ok(retry_unavailable())
                }
                Err(error)
                    if matches!(&error, PeerApplicationError::Message(CommandError::Append(source))
                        if self.store.classify_append_failure(source) == trogon_decider_runtime::AppendFailure::WriteConflict)
                        || matches!(
                            &error,
                            PeerApplicationError::Message(CommandError::Decide(MessageError::Guard(
                                trogon_peer::HeartbeatError::ClockRegression
                            )))
                        ) =>
                {
                    let (winner, current_position) = self.load_with_position(owner, reference.peer_id()).await?;
                    if matches!(&error, PeerApplicationError::Message(CommandError::Decide(_)))
                        && current_position <= candidate_position
                    {
                        self.cache.orphan(&key).await?;
                        return Err(error);
                    }
                    if !winner
                        .batches
                        .iter()
                        .any(|batch| batch.batch_id.as_deref() == Some(key.batch().as_str()))
                    {
                        self.cache.orphan(&key).await?;
                    }
                    if winner.awaiting_human() {
                        self.live(owner, &reference, &winner)?;
                        Ok(retry_unavailable())
                    } else if let Some(batch) = winner.batches.iter().find(|batch| winner.batch_pending(batch)) {
                        self.live(owner, &reference, &winner)?;
                        self.replay(owner, reference.peer_id(), &winner, batch, expected.as_ref())
                            .await
                    } else if retries_left > 0 {
                        retries_left -= 1;
                        continue;
                    } else {
                        Err(error)
                    }
                }
                Err(
                    error @ PeerApplicationError::Message(
                        CommandError::Decide(_) | CommandError::ReplayLimitExceeded(_),
                    ),
                ) => {
                    self.cache.orphan(&key).await?;
                    Err(error)
                }
                Err(error) => Err(error),
            };
        }
    }
    async fn replay(
        &self,
        owner: &TrustedPeerOwner,
        peer: &PeerId,
        state: &PeerState,
        batch: &proto::PeerBatch,
        expected: Option<&MessageId>,
    ) -> ApplicationResult<proto::PrepareBatchResponse, S> {
        // A competing writer may have won between selection and append.
        if let Some(id) = expected
            && (batch.message_ids != [id.as_str()]
                || !state.inbox.iter().any(|entry| {
                    entry.message.message_id.as_deref() == Some(id.as_str())
                        && entry.message.reply_to_message_id.is_none()
                }))
        {
            return Ok(idle());
        }
        let key = PresentationKey::new(
            owner.tenant().clone(),
            peer.clone(),
            BatchId::new(batch.batch_id.clone().ok_or(PeerApplicationError::Scope)?)?,
        );
        let cached = match self.cache.read(&key).await {
            Ok(record) => record,
            Err(PeerPortError::Unavailable) => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(record) = cached {
            let metadata_matches = record.messages().iter().all(|m| {
                state.inbox.iter().any(|entry| {
                    entry.message == m.metadata && entry.message.recipient_peer_id.as_deref() == Some(peer.as_str())
                })
            });
            if record.batch() == batch
                && metadata_matches
                && PeerContext::render(batch, record.messages()).is_ok_and(|frame| frame.as_str() == record.frame())
            {
                return Ok(response(
                    Some(batch.clone()),
                    record.messages().to_vec(),
                    proto::ContentAvailability::CONTENT_AVAILABILITY_AVAILABLE,
                ));
            }
        }
        Ok(response(
            Some(batch.clone()),
            Vec::new(),
            proto::ContentAvailability::CONTENT_AVAILABILITY_RETRY_UNAVAILABLE,
        ))
    }
}
fn idle() -> proto::PrepareBatchResponse {
    response(
        None,
        Vec::new(),
        proto::ContentAvailability::CONTENT_AVAILABILITY_AVAILABLE,
    )
}

fn retry_unavailable() -> proto::PrepareBatchResponse {
    response(
        None,
        Vec::new(),
        proto::ContentAvailability::CONTENT_AVAILABILITY_RETRY_UNAVAILABLE,
    )
}

fn response(
    batch: Option<proto::PeerBatch>,
    messages: Vec<proto::PreparedMessage>,
    availability: proto::ContentAvailability,
) -> proto::PrepareBatchResponse {
    proto::PrepareBatchResponse {
        batch: batch.map(MessageField::some).unwrap_or_default(),
        messages,
        content_availability: Some(availability.into()),
        reserved_turn_attempt: None,
    }
}

fn is_expected_non_reply(record: &IntakenMessage, expected: &MessageId) -> bool {
    record.message_id() == expected && record.metadata().reply_to_message_id.is_none()
}
