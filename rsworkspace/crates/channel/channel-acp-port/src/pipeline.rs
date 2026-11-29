//! The platform-neutral half of a bridge: from a redeemed inbound message to
//! the agent and back. A bridge supplies only what is truly its platform's:
//! decoding its raw payload ([`DecodeInbound`]) and talking to its API
//! ([`SendTyping`], [`SendText`]).

use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use async_nats::jetstream::AckKind;
use async_nats::jetstream::consumer::{DeliverPolicy, pull};
use futures::stream::{FuturesOrdered, FuturesUnordered, StreamExt as _};
use tracing::{error, info, warn};
use trogon_channel::{
    Activity, Adopted, AgentId, AgentPort, AgentPortError as _, AgentSessionId, ChannelAccount, ChannelStore,
    ChannelStoreError, Command, ConversationId, ConversationKey, ConversationRecord, Endpoint, InboundEvent,
    PrincipalId, ReleaseReason, Sender,
};
use trogon_nats::jetstream::{ClaimResolveError, ClaimResolver, ObjectStoreGet};
use trogon_std::NowV7;

use crate::BufferedRenderClient;
use crate::constants::{
    INBOUND_ACK_WAIT, INBOUND_MAX_DELIVER, NEW_SESSION_ACKNOWLEDGEMENT, REPLY_INTERRUPTED, REPLY_STOPPED,
    REPLY_UNANSWERED,
};
use crate::dead_letters::{DeadLetters, Settled};
use crate::group_admission::GroupAdmission;
use crate::lanes::Lanes;
use crate::live_reply::{LiveReply, interval_after};
use crate::outbound::{EditText, SendText, SendTyping};
use crate::turn_limit::TurnLimit;

/// Normalize one platform's raw inbound payload into the channel-neutral event
/// and the place its reply goes.
#[allow(async_fn_in_trait)]
pub trait DecodeInbound {
    /// Where a reply to the decoded message is sent.
    type ReplyTo: Copy;
    /// Why a message the bridge does carry could not be placed yet (a lookup
    /// that failed). Such a message is left for redelivery, like any failure,
    /// never dropped or guessed at.
    type Error: std::error::Error + 'static;

    /// `Ok(None)` for whatever the bridge does not carry, unparseable bytes
    /// included: the pipeline acks and drops it, and it stays on the raw stream
    /// with full fidelity.
    ///
    /// Async because some platforms need a lookup to place a message (a
    /// Discord thread names its parent channel only through the API).
    async fn decode(&self, body: &[u8]) -> Result<Option<(InboundEvent, Self::ReplyTo)>, Self::Error>;
}

/// The endpoint of whoever sent a message, which is not the conversation's
/// endpoint: a group chat is one endpoint shared by everyone in it, so
/// authorizing the chat says nothing about authorizing the speaker. Named rather
/// than inlined because that distinction is the only thing it exists to keep.
pub fn sender_endpoint(account: &ChannelAccount, sender: &Sender) -> Endpoint {
    account.endpoint_for(sender.platform_user_id.token())
}

pub struct Pipeline<'a, P, D, O, G, S> {
    pub store: &'a ChannelStore,
    pub port: &'a P,
    pub renderer: &'a BufferedRenderClient,
    pub inbound: &'a D,
    pub outbound: &'a O,
    pub claims: &'a ClaimResolver<S>,
    pub account: &'a ChannelAccount,
    pub agent_id: &'a AgentId,
    pub ids: &'a G,
    /// Who may open a group chat no principal owns yet.
    pub group_admission: GroupAdmission,
}

/// Failures while processing one inbound message. Source errors stay typed so
/// callers can match or log the causal chain without stringifying at the boundary.
#[derive(Debug, thiserror::Error)]
pub enum PipelineError<PE, SE, OE>
where
    PE: std::error::Error + 'static,
    SE: std::error::Error + 'static,
    OE: std::error::Error + 'static,
{
    #[error("failed to acknowledge message")]
    Ack(#[source] async_nats::Error),
    #[error("failed to redeem claim-checked message")]
    Claim(#[source] ClaimResolveError<SE>),
    #[error("failed to place the message")]
    Decode(#[source] Box<dyn std::error::Error>),
    #[error(transparent)]
    Store(#[from] ChannelStoreError),
    #[error("failed to create an agent session")]
    CreateSession(#[source] PE),
    #[error("prompt failed on session {session}")]
    Prompt {
        session: AgentSessionId,
        #[source]
        source: PE,
    },
    #[error(
        "prompt failed on session {session} and again on a fresh session, so the session was not the cause (first: {first}; retry: {retry})"
    )]
    PromptRetry {
        session: AgentSessionId,
        first: PE,
        retry: PE,
    },
    #[error("failed to send reply text")]
    SendText(#[source] OE),
}

pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

async fn ack<PE, SE, OE>(msg: &async_nats::jetstream::Message) -> Result<(), PipelineError<PE, SE, OE>>
where
    PE: std::error::Error + 'static,
    SE: std::error::Error + 'static,
    OE: std::error::Error + 'static,
{
    msg.ack().await.map_err(PipelineError::Ack)
}

/// The durable pull consumer [`Pipeline::consume`] is built for. Its delivery
/// settings and the heartbeat in `consume` are one contract (the heartbeat
/// must beat well inside `ack_wait`), so they live together here rather than
/// in each bridge. A bridge adds only what is its own, such as a subject
/// filter.
pub fn inbound_consumer_config(durable_name: String) -> pull::Config {
    pull::Config {
        durable_name: Some(durable_name),
        // Honoured only when the durable does not exist yet, so a first run
        // answers what arrives from now on instead of replaying everything the
        // stream still retains. Restarts resume from the durable's own ack
        // floor.
        deliver_policy: DeliverPolicy::New,
        ack_wait: INBOUND_ACK_WAIT,
        max_deliver: INBOUND_MAX_DELIVER,
        ..Default::default()
    }
}

/// A `/new` and whether its sender may use it, settled once on admission so
/// the lane and the turn act on the same answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewSession {
    Authorized,
    Refused,
}

/// Where an admitted message goes in its chat's lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Admission {
    /// Behind everything already there.
    Queue,
    /// Ahead of what is waiting, stopping the turn that is running. For an
    /// authorized `/new`, which is usually sent to escape that turn.
    Preempt,
}

/// A decoded message waiting for, or holding, its chat's lane. Shared rather
/// than cloned: the lane keeps it for the heartbeat while its turn runs.
struct Turn<R> {
    msg: async_nats::jetstream::Message,
    event: InboundEvent,
    reply_to: R,
    new_session: Option<NewSession>,
    admission: Admission,
    /// Raised when a `/new` preempts this turn. The turn stops at its prompt,
    /// the one place it waits on the agent, so the writes around it are never
    /// cut short; raised anywhere else, the turn simply finishes first.
    stop: tokio::sync::Notify,
    /// Set with `stop`, so a turn stopped before it started (waiting for room
    /// under the turn limit) ends at once instead of doing a turn's work first.
    stopped: std::cell::Cell<bool>,
    /// The conversation the message belongs to, worked out once.
    key: ConversationKey,
}

impl<R> Turn<R> {
    /// The lane a message runs in: its conversation, which is its chat, or its
    /// thread on a platform that has them. Messages in one conversation must
    /// reach it in order; messages in two share nothing that needs ordering.
    fn lane(&self) -> &ConversationKey {
        &self.key
    }
}

/// Turns due to start but held back by the turn limit, in the order they
/// became due, except that a `/new` goes ahead of the rest (behind any earlier
/// `/new`), the same rule a chat's own lane keeps.
struct Ready<T> {
    turns: VecDeque<Rc<Turn<T>>>,
    ahead: usize,
}

impl<T> Default for Ready<T> {
    fn default() -> Self {
        Self {
            turns: VecDeque::new(),
            ahead: 0,
        }
    }
}

impl<T> Ready<T> {
    fn push(&mut self, turn: Rc<Turn<T>>) {
        match turn.admission {
            Admission::Preempt => {
                self.turns.insert(self.ahead, turn);
                self.ahead += 1;
            }
            Admission::Queue => self.turns.push_back(turn),
        }
    }

    fn pop(&mut self) -> Option<Rc<Turn<T>>> {
        let turn = self.turns.pop_front()?;
        self.ahead = self.ahead.saturating_sub(1);
        Some(turn)
    }

    fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }
}

/// Admit a turn to its chat's lane, and return it if it should start now. A
/// preempting turn stops the running one, unless that is itself preempting:
/// it is already doing what this one asks.
fn enqueue<R>(lanes: &mut Lanes<ConversationKey, Rc<Turn<R>>>, turn: Rc<Turn<R>>) -> Option<Rc<Turn<R>>> {
    let lane = turn.lane().clone();
    match turn.admission {
        Admission::Queue => lanes.push(lane, turn),
        Admission::Preempt => {
            if let Some(current) = lanes
                .running(&lane)
                .filter(|current| current.admission == Admission::Queue)
            {
                current.stop.notify_one();
                current.stopped.set(true);
            }
            lanes.push_ahead(lane, turn)
        }
    }
}

impl<P, D, O, G, S> Pipeline<'_, P, D, O, G, S>
where
    P: AgentPort,
    D: DecodeInbound,
    O: SendTyping<D::ReplyTo> + EditText<D::ReplyTo>,
    G: NowV7,
    S: ObjectStoreGet,
{
    /// A room no principal owns, opened by a sender who is linked themselves,
    /// as [`GroupAdmission::LinkedSender`] allows: linked in its own name, with
    /// the sender recorded as who opened it. `None` when the policy is manual,
    /// the chat is the sender's own (a direct message), or the sender is
    /// unknown too.
    async fn adopt(&self, event: &InboundEvent) -> Result<Option<PrincipalId>, ChannelStoreError> {
        if self.group_admission == GroupAdmission::Manual
            || sender_endpoint(self.account, &event.sender) == event.endpoint
        {
            return Ok(None);
        }
        let Some(adopter) = self.sender_principal(event).await? else {
            return Ok(None);
        };
        let adopted = self.store.adopt_room(&adopter, &event.endpoint).await?;
        if let Adopted::Opened(room) = &adopted {
            warn!(room = %event.endpoint, principal = %room, adopted_by = %adopter, "A linked sender opened a room; everyone in it is now answered");
        }
        Ok(Some(adopted.principal()))
    }

    /// The principal of whoever sent `event`, if they are linked.
    async fn sender_principal(&self, event: &InboundEvent) -> Result<Option<PrincipalId>, ChannelStoreError> {
        self.store
            .principal_for(&sender_endpoint(self.account, &event.sender))
            .await
    }

    /// Whether the individual who sent this message is a known principal. The
    /// conversation gate authorizes the chat, which in a group is everyone in
    /// it; destructive commands ask the narrower question.
    async fn sender_is_authorized(&self, event: &InboundEvent) -> Result<bool, ChannelStoreError> {
        Ok(self.sender_principal(event).await?.is_some())
    }

    /// Drop the conversation's pointer to its session, then tell the agent it
    /// can let go. In that order: a crash in between leaves an orphaned agent
    /// session, which costs the agent some memory, where the reverse order
    /// resurrects a session the user just asked to be rid of. Redelivery is
    /// safe for the same reason, since the pointer is already gone.
    async fn release_current_session(
        &self,
        conversation_id: &ConversationId,
        record: &mut ConversationRecord,
    ) -> Result<(), ChannelStoreError> {
        let Some(session) = record.current_session.take() else {
            return Ok(());
        };
        record.last_activity_at = now_unix();
        self.store.update_conversation(conversation_id, record).await?;
        self.renderer.discard(session.as_str());

        let release = self.port.release_session(&session, ReleaseReason::NewSession).await;
        info!(
            conversation = %conversation_id,
            session = %session,
            cancelled = ?release.cancelled,
            closed = ?release.closed,
            "Released session"
        );
        Ok(())
    }

    /// Consume inbound messages until the stream ends, then let the turns
    /// already started finish. Each chat gets a lane: its messages reach the
    /// agent one at a time and in order, while other chats' turns run alongside
    /// instead of waiting behind it.
    ///
    /// Every message admitted and not yet acked, running or queued behind its
    /// chat's running turn, is marked in progress every `progress_every`, which
    /// must be shorter than the consumer's `ack_wait`. A turn legitimately runs
    /// for minutes, and without that JetStream would redeliver a message that is
    /// still being answered, or still waiting its turn, and prompt the agent with
    /// it twice.
    ///
    /// A failure leaves the message unacked, so JetStream redelivers it, until
    /// the delivery that fails is the last one `dead_letters` allows: that one
    /// is stored as a dead letter and terminated instead of vanishing. Errors
    /// receiving from the consumer are logged and skipped. Dropping the future
    /// abandons any turns in flight, which are then redelivered like any other
    /// unacked message.
    ///
    /// At most `limit` turns run at once across every chat. A chat whose turn
    /// is due while the bridge is at the limit waits, in the order its turn
    /// became due (a `/new` ahead of the rest), and starts as the next turn
    /// anywhere ends; it is heartbeated meanwhile like any pending message.
    pub async fn consume<M, E>(
        &self,
        mut messages: M,
        progress_every: Duration,
        limit: TurnLimit,
        dead_letters: &DeadLetters,
    ) where
        M: futures::Stream<Item = Result<async_nats::jetstream::Message, E>> + Unpin,
        E: std::fmt::Display,
    {
        let mut lanes: Lanes<ConversationKey, Rc<Turn<D::ReplyTo>>> = Lanes::default();
        // Decoding can mean an object-store fetch, so it runs here, off the
        // loop, instead of stalling every chat's turn. Ordered, so two messages
        // from one chat still join their lane in the order they arrived.
        let mut admitting = FuturesOrdered::new();
        let mut running = FuturesUnordered::new();
        // Turns due to start but held back by the limit.
        let mut ready = Ready::default();
        let mut progress = interval_after(progress_every);
        let mut open = true;

        while open || !admitting.is_empty() || !running.is_empty() || !ready.is_empty() {
            while running.len() < limit.get()
                && let Some(due) = ready.pop()
            {
                running.push(self.run_turn(due, dead_letters));
            }
            tokio::select! {
                next = messages.next(), if open => match next {
                    None => open = false,
                    Some(Err(e)) => warn!(error = %e, "Error receiving from inbound consumer"),
                    Some(Ok(msg)) => admitting.push_back(async move {
                        // Kept to settle a failure with, since admitting takes
                        // the message; a clone shares its payload.
                        let kept = msg.clone();
                        match self.admit(msg).await {
                            Ok(admitted) => admitted,
                            Err(e) => {
                                self.fail(&kept, &e, None, dead_letters).await;
                                None
                            }
                        }
                    }),
                },
                Some(admitted) = admitting.next(), if !admitting.is_empty() => {
                    if let Some(due) = admitted.and_then(|turn| enqueue(&mut lanes, Rc::new(turn))) {
                        ready.push(due);
                    }
                }
                Some(lane) = running.next(), if !running.is_empty() => {
                    if let Some(next) = lanes.finish(&lane) {
                        ready.push(next);
                    }
                }
                _ = progress.tick() => {
                    // All at once: a backlog held back by the turn limit is
                    // marked in one round rather than one message at a time.
                    let marks = lanes.iter().map(|turn| async move {
                        if let Err(e) = turn.msg.ack_with(AckKind::Progress).await {
                            warn!(error = %e, conversation_key = %turn.lane(), "Failed to mark a pending message in progress");
                        }
                    });
                    futures::future::join_all(marks).await;
                }
            }
        }
    }

    /// Decode a raw message into a turn, or ack and drop one the bridge does
    /// not carry. A `/new` is authorized here rather than in the turn, because
    /// whether it may stop the chat's running turn has to be known before it is
    /// queued. A redelivered one that was already answered preempts nothing: it
    /// is only going to be acked, and stopping a later message for it would
    /// lose that message.
    async fn admit(
        &self,
        msg: async_nats::jetstream::Message,
    ) -> Result<Option<Turn<D::ReplyTo>>, PipelineError<P::Error, S::Error, <O as SendText<D::ReplyTo>>::Error>> {
        match self.decode(&msg).await? {
            Some((event, reply_to)) => {
                let new_session = match event.command {
                    Some(Command::NewSession) if self.sender_is_authorized(&event).await? => {
                        Some(NewSession::Authorized)
                    }
                    Some(Command::NewSession) => Some(NewSession::Refused),
                    None => None,
                };
                let admission = if new_session == Some(NewSession::Authorized)
                    && !self.store.is_handled(&event.endpoint, &event.message_ref).await?
                {
                    Admission::Preempt
                } else {
                    Admission::Queue
                };
                Ok(Some(Turn {
                    msg,
                    key: event.conversation_key(),
                    event,
                    reply_to,
                    new_session,
                    admission,
                    stop: tokio::sync::Notify::new(),
                    stopped: std::cell::Cell::new(false),
                }))
            }
            None => ack(&msg).await.map(|()| None),
        }
    }

    /// Run one turn to its end and hand back its lane, so the next message
    /// waiting in that chat can start.
    async fn run_turn(&self, turn: Rc<Turn<D::ReplyTo>>, dead_letters: &DeadLetters) -> ConversationKey {
        if turn.stopped.get() {
            if let Err(e) = self.stopped(&turn.msg, turn.lane()).await {
                self.fail(&turn.msg, &e, Some(turn.lane()), dead_letters).await;
            }
            return turn.lane().clone();
        }
        if let Err(e) = self.process(&turn).await {
            self.fail(&turn.msg, &e, Some(turn.lane()), dead_letters).await;
        }
        turn.lane().clone()
    }

    /// A delivery failed: leave it for redelivery, or, if it was the last one,
    /// store it as a dead letter. If even that fails, it stays unacked and
    /// JetStream's own exhaustion applies.
    async fn fail(
        &self,
        msg: &async_nats::jetstream::Message,
        error: &PipelineError<P::Error, S::Error, <O as SendText<D::ReplyTo>>::Error>,
        conversation: Option<&ConversationKey>,
        dead_letters: &DeadLetters,
    ) {
        let conversation = conversation.map(ConversationKey::kv_key);
        match dead_letters.settle(msg, error).await {
            Ok(Settled::Retry { delivered }) => {
                error!(
                    ?error,
                    conversation_key = ?conversation,
                    delivered,
                    "Failed to process inbound message; leaving unacked for redelivery"
                );
            }
            Ok(Settled::DeadLettered { delivered }) => {
                error!(
                    ?error,
                    conversation_key = ?conversation,
                    delivered,
                    "Failed to process inbound message on its last delivery; stored as a dead letter"
                );
            }
            Err(settle_error) => {
                error!(?error, conversation_key = ?conversation, settle_error = ?settle_error, "Failed to process inbound message, and could not store it as a dead letter; if this was its last delivery, it is lost");
            }
        }
    }

    /// Prompt, unless a `/new` stops the turn first (`None`). A stopped prompt
    /// is cancelled at the agent and whatever it streamed is discarded, so
    /// nothing of it leaks into the reply of the turn that comes next.
    ///
    /// While the agent writes, the reply so far is shown through `live` (see
    /// [`LiveReply::follow`]).
    async fn prompt_or_stop(
        &self,
        session: &AgentSessionId,
        event: &InboundEvent,
        stop: &tokio::sync::Notify,
        live: &mut LiveReply<<O as SendText<D::ReplyTo>>::Message>,
        reply_to: D::ReplyTo,
    ) -> Option<Result<trogon_channel::PromptOutcome, P::Error>> {
        self.renderer.begin_turn(session.as_str());
        let prompt = async {
            tokio::select! {
                result = self.port.prompt(session, event) => Some(result),
                () = stop.notified() => {
                    if let Err(e) = self.port.cancel(session).await {
                        warn!(error = %e, session = %session, "Failed to cancel a prompt stopped by /new");
                    }
                    self.renderer.discard(session.as_str());
                    None
                }
            }
        };
        live.follow(prompt, self.renderer, session.as_str(), self.outbound, reply_to)
            .await
    }

    /// A `/new` stopped this turn. Its message is acked, not left for
    /// redelivery: the user asked to be rid of it, and a redelivery would replay
    /// it into the very session the reset opens.
    async fn stopped(
        &self,
        msg: &async_nats::jetstream::Message,
        key: &ConversationKey,
    ) -> Result<(), PipelineError<P::Error, S::Error, <O as SendText<D::ReplyTo>>::Error>> {
        info!(conversation_key = %key, "Turn stopped by /new; dropping its message");
        ack(msg).await
    }

    /// Redeem and decode one raw gateway message. `None` is a message the bridge
    /// does not carry, which the caller acks and drops.
    async fn decode(
        &self,
        msg: &async_nats::jetstream::Message,
    ) -> Result<Option<(InboundEvent, D::ReplyTo)>, PipelineError<P::Error, S::Error, <O as SendText<D::ReplyTo>>::Error>>
    {
        // A message over the NATS max payload reaches the stream as an empty
        // body plus claim headers, so the parse below has to run on the redeemed
        // bytes. A failure here returns Err rather than acking: the message is
        // real and recoverable, and dropping it would lose it permanently while
        // blaming the parser.
        let body = self
            .claims
            .resolve(msg.headers.as_ref(), msg.payload.clone())
            .await
            .map_err(PipelineError::Claim)?;
        self.inbound
            .decode(&body)
            .await
            .map_err(|e| PipelineError::Decode(Box::new(e)))
    }

    /// Process one raw gateway message end to end. Unrecoverable messages
    /// (unparseable, unauthorized, kinds the bridge does not carry) are acked and
    /// dropped; processing errors return `Err` with the message unacked so
    /// JetStream redelivers.
    pub async fn handle_message(
        &self,
        msg: &async_nats::jetstream::Message,
    ) -> Result<(), PipelineError<P::Error, S::Error, <O as SendText<D::ReplyTo>>::Error>> {
        match self.admit(msg.clone()).await? {
            Some(turn) => self.process(&turn).await,
            None => Ok(()),
        }
    }

    /// The reply is out: remember the message, then ack it. A marker that cannot
    /// be written is logged rather than failing the message, because the reply
    /// has already been sent and leaving it unacked would guarantee the
    /// duplicate the marker exists to prevent.
    async fn finish(
        &self,
        msg: &async_nats::jetstream::Message,
        event: &InboundEvent,
    ) -> Result<(), PipelineError<P::Error, S::Error, <O as SendText<D::ReplyTo>>::Error>> {
        if let Err(e) = self.store.mark_handled(&event.endpoint, &event.message_ref).await {
            warn!(error = %e, endpoint = %event.endpoint, message = %event.message_ref, "Could not record the message as handled; a redelivery would answer it again");
        }
        ack(msg).await
    }

    /// Everything after decoding: identity, conversation, prompt, reply.
    async fn process(
        &self,
        turn: &Turn<D::ReplyTo>,
    ) -> Result<(), PipelineError<P::Error, S::Error, <O as SendText<D::ReplyTo>>::Error>> {
        let mut live = LiveReply::new();
        let answered = self.answer(turn, &mut live).await;
        // A failed turn is redelivered and answered again in new messages, so
        // what it showed is marked rather than left looking like the answer. A
        // failed ack is not such a failure: it comes after the reply is
        // finished (or after a `/new` closed it as stopped), and a redelivery
        // finds the message already handled instead of answering it again.
        if answered
            .as_ref()
            .is_err_and(|error| !matches!(error, PipelineError::Ack(_)))
        {
            live.mark(self.outbound, turn.reply_to, REPLY_INTERRUPTED).await;
        }
        answered
    }

    /// [`process`](Self::process), showing the reply through `live`.
    async fn answer(
        &self,
        turn: &Turn<D::ReplyTo>,
        live: &mut LiveReply<<O as SendText<D::ReplyTo>>::Message>,
    ) -> Result<(), PipelineError<P::Error, S::Error, <O as SendText<D::ReplyTo>>::Error>> {
        let (msg, event, reply_to) = (&turn.msg, &turn.event, turn.reply_to);
        // Delivery is at least once: a turn whose reply went out but whose ack
        // did not reach the server comes back. Answering it again would repeat
        // the agent's work and the user's reply, so it is acked and dropped.
        if self.store.is_handled(&event.endpoint, &event.message_ref).await? {
            info!(endpoint = %event.endpoint, message = %event.message_ref, "Message already answered; acking the redelivery");
            return ack(msg).await;
        }

        let principal = match self.store.principal_for(&event.endpoint).await? {
            Some(principal) => principal,
            None => match self.adopt(event).await? {
                Some(principal) => principal,
                None => {
                    info!(endpoint = %event.endpoint, "Unknown endpoint; ignoring (no principal linked)");
                    return ack(msg).await;
                }
            },
        };

        let now = now_unix();
        let key = turn.lane();
        // A thread's conversation is marked active before it is used, so an
        // idle sweep that has not reached it yet leaves it alone; one that
        // already forgot it leaves this turn to start afresh.
        let existing = match self.store.conversation_for(key).await? {
            Some((id, mut record)) if key.is_thread() => match self.store.mark_active(&id, &mut record, now).await? {
                Activity::Marked => Some((id, record)),
                Activity::Gone => {
                    info!(conversation_key = %key, "Thread was forgotten as idle; starting afresh");
                    None
                }
            },
            found => found,
        };
        let (conversation_id, mut record) = match existing {
            Some(found) => found,
            None => {
                // Routing policy: every new conversation binds to the single
                // configured agent. Sticky from here on.
                let record = ConversationRecord {
                    principal: principal.clone(),
                    agent_id: self.agent_id.clone(),
                    current_session: None,
                    created_at: now,
                    last_activity_at: now,
                };
                self.store
                    .create_conversation(key, &record, self.ids)
                    .await?
                    .into_conversation(key, record)
            }
        };

        match turn.new_session {
            None => {}
            Some(NewSession::Authorized) => {
                self.release_current_session(&conversation_id, &mut record).await?;
                if event.text.is_none() {
                    self.outbound
                        .send_text(reply_to, NEW_SESSION_ACKNOWLEDGEMENT)
                        .await
                        .map_err(PipelineError::SendText)?;
                    return self.finish(msg, event).await;
                }
            }
            Some(NewSession::Refused) => {
                // The command is refused, not the message. Whatever followed
                // the trigger is still the user talking to the agent, and the
                // trigger itself is never forwarded.
                warn!(
                    conversation = %conversation_id,
                    sender = %event.sender.platform_user_id,
                    "Sender is not a linked principal; ignoring new-session command"
                );
            }
        }

        if event.text.is_none() {
            return ack(msg).await;
        }

        let mut active_session = match record.current_session.clone() {
            Some(session) => session,
            None => {
                let session = self
                    .port
                    .create_session(&record)
                    .await
                    .map_err(PipelineError::CreateSession)?;
                record.current_session = Some(session.clone());
                if let Err(error) = self.store.update_conversation(&conversation_id, &record).await {
                    // The write is what makes this session the conversation's.
                    // Without it the conversation still points nowhere and the
                    // redelivery of this message opens another session, so this one
                    // would be named by nothing and freed by nobody.
                    let release = self.port.release_session(&session, ReleaseReason::Unrecorded).await;
                    warn!(
                        conversation = %conversation_id,
                        session = %session,
                        cancelled = ?release.cancelled,
                        closed = ?release.closed,
                        "Could not point the conversation at the session opened for it; released it instead"
                    );
                    return Err(PipelineError::Store(error));
                }
                session
            }
        };

        let _ = self.outbound.typing(reply_to).await;

        let Some(prompted) = self
            .prompt_or_stop(&active_session, event, &turn.stop, live, reply_to)
            .await
        else {
            live.mark(self.outbound, reply_to, REPLY_STOPPED).await;
            return self.stopped(msg, turn.lane()).await;
        };
        let outcome = match prompted {
            Ok(outcome) => outcome,
            // Only a session the agent no longer has is repaired here, and
            // repaired in place: sessions are ephemeral and belong to the
            // agent, so routing policy never re-runs. Every other failure is
            // left to redelivery, because rotating on a timeout or a transport
            // blip would throw away a conversation that was merely unreachable.
            //
            // Whether the session is really gone is a guess (see
            // `AgentPortError::is_session_lost`), so nothing is committed until
            // the fresh session has answered. A wrong guess then costs one unused
            // session instead of the conversation's history, which is the whole
            // reason the pointer is not moved first.
            Err(first_error) if first_error.is_session_lost() => {
                warn!(error = %first_error, session = %active_session, "Agent may no longer have the session; trying a fresh one");
                let fresh = match self.port.create_session(&record).await {
                    Ok(fresh) => fresh,
                    Err(error) => {
                        // The first prompt may already have streamed into this
                        // session's buffer; drop it before redelivery retries.
                        self.renderer.discard(active_session.as_str());
                        return Err(PipelineError::CreateSession(error));
                    }
                };

                // What the first attempt showed stays up until the retry writes
                // something, and whatever it was doing has stopped.
                live.drop_status(self.outbound, reply_to).await;

                let Some(retried) = self.prompt_or_stop(&fresh, event, &turn.stop, live, reply_to).await else {
                    // Nothing points at the fresh session yet, so the reset
                    // that stopped this turn cannot release it; this has to.
                    let release = self.port.release_session(&fresh, ReleaseReason::Unrecorded).await;
                    self.renderer.discard(active_session.as_str());
                    info!(
                        session = %fresh,
                        cancelled = ?release.cancelled,
                        closed = ?release.closed,
                        "Released the session opened to repair a suspected loss; /new stopped its turn"
                    );
                    live.mark(self.outbound, reply_to, REPLY_STOPPED).await;
                    return self.stopped(msg, turn.lane()).await;
                };
                match retried {
                    Ok(outcome) => {
                        record.current_session = Some(fresh.clone());
                        if let Err(error) = self.store.update_conversation(&conversation_id, &record).await {
                            // The stored pointer still names active_session and
                            // every later repair mints its own id, so nothing
                            // will ever read this reply or hand this session
                            // back. Redelivery retries the prompt on the session
                            // the conversation still has.
                            let release = self.port.release_session(&fresh, ReleaseReason::Unrecorded).await;
                            self.renderer.discard(fresh.as_str());
                            self.renderer.discard(active_session.as_str());
                            warn!(
                                conversation = %conversation_id,
                                session = %fresh,
                                cancelled = ?release.cancelled,
                                closed = ?release.closed,
                                "Could not point the conversation at the fresh session; released it instead"
                            );
                            return Err(PipelineError::Store(error));
                        }
                        self.renderer.discard(active_session.as_str());

                        // The suspicion that got us here is a guess, so the
                        // agent may well still have the old session. Nothing
                        // points at it now, and only the agent can free it, so
                        // release it rather than let a wrong guess orphan a live
                        // session for the agent's lifetime. Release is
                        // best-effort by contract: one that really was lost
                        // simply reports failed steps.
                        let release = self
                            .port
                            .release_session(&active_session, ReleaseReason::Replaced)
                            .await;
                        info!(
                            conversation = %conversation_id,
                            session = %active_session,
                            replaced_by = %fresh,
                            cancelled = ?release.cancelled,
                            closed = ?release.closed,
                            "Released the session a fresh one replaced"
                        );

                        active_session = fresh;
                        outcome
                    }
                    // A fresh session failed the same way, so the session was
                    // never the problem: the prompt itself is being rejected.
                    // Hand back the session nobody used and leave the
                    // conversation where it was, so redelivery retries the
                    // prompt rather than compounding the rotation.
                    Err(retry_error) => {
                        let release = self.port.release_session(&fresh, ReleaseReason::RepairFailed).await;
                        self.renderer.discard(fresh.as_str());
                        // The original prompt may have streamed into
                        // active_session before failing; without this,
                        // redelivery joins that partial turn to the next.
                        self.renderer.discard(active_session.as_str());
                        info!(
                            conversation = %conversation_id,
                            session = %fresh,
                            cancelled = ?release.cancelled,
                            closed = ?release.closed,
                            "Released the session opened to repair a suspected loss"
                        );
                        return Err(PipelineError::PromptRetry {
                            session: active_session,
                            first: first_error,
                            retry: retry_error,
                        });
                    }
                }
            }
            Err(source) => {
                // Prompt can stream agent chunks into the buffer before failing.
                // JetStream will redeliver, so leave nothing for the next turn
                // to take_buffer and join onto a fresh reply.
                self.renderer.discard(active_session.as_str());
                return Err(PipelineError::Prompt {
                    session: active_session,
                    source,
                });
            }
        };

        record.last_activity_at = now_unix();
        self.store.update_conversation(&conversation_id, &record).await?;

        // The finished reply, through the same messages it was shown in while
        // being written, or sent whole if the turn was too quick to show.
        match self.renderer.take_buffer(active_session.as_str()) {
            Some(text) => live
                .show(self.outbound, reply_to, &text)
                .await
                .map_err(PipelineError::SendText)?,
            // A repaired session can write nothing after the lost one showed
            // something. Nothing follows, so that is closed as it stands.
            None => {
                warn!(outcome = ?outcome, session = %active_session, "Agent turn produced no text");
                live.mark(self.outbound, reply_to, REPLY_UNANSWERED).await;
            }
        }

        self.finish(msg, event).await
    }
}
