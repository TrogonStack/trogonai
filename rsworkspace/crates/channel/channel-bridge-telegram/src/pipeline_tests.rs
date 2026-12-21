use crate::constants::TEXT_CHUNK_LIMIT;
use crate::parse::TelegramDecoder;
use acp_nats::ClientHandler;
use agent_client_protocol::v1::schema::{ContentBlock, ContentChunk, SessionNotification, SessionUpdate, TextContent};
use channel_acp_port::{
    BufferedRenderClient, DeadLetters, DeliveryLimit, EditText, Pipeline, PipelineError, SendText, SendTyping,
    TurnLimit, chunk_utf16,
};
use futures::StreamExt;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use trogon_channel::store::PrincipalRecord;
use trogon_channel::{
    AgentId, AgentPortError, AgentSessionId, ChannelAccount, ChannelStore, CommandTriggers, Endpoint, InboundEvent,
    PrincipalId, PromptOutcome, ReleaseReason, ReleaseStep, SessionRelease,
};
use trogon_nats::jetstream::{ClaimBucket, ClaimBucketBinding, ClaimResolver, MockObjectStore};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::UuidV7Generator;

use trogon_nats::jetstream::{
    ClaimCheckPublisher, ClaimRetention, DEFAULT_CLAIM_BUCKET, MaxPayload, NatsJetStreamClient, NatsObjectStore,
};

/// What the bridge is configured as, in the form the config hands over: checked
/// once, so nothing downstream can be handed an account that is not a token.
fn bridge_account() -> ChannelAccount {
    ChannelAccount::new("telegram", "mybot").expect("valid account")
}

fn configured_agent() -> AgentId {
    AgentId::new("default").expect("valid agent id")
}

#[derive(Debug, thiserror::Error)]
#[error("fake agent failure (session_lost={session_lost})")]
struct FakeError {
    session_lost: bool,
}

impl AgentPortError for FakeError {
    fn is_session_lost(&self) -> bool {
        self.session_lost
    }
}

/// Simulates the agent side: mints sessions, records prompts, and streams a
/// reply into the renderer the way real session notifications would.
struct FakePort {
    renderer: Rc<BufferedRenderClient>,
    reply: String,
    sessions_created: RefCell<u32>,
    prompted: RefCell<Vec<(String, String)>>,
    /// The file handles each prompt came with.
    attached: RefCell<Vec<Vec<String>>>,
    released: RefCell<Vec<(String, ReleaseReason)>>,
    /// How many upcoming prompts fail with an error classified as a lost
    /// session. One models a session the agent really did forget, so the fresh
    /// session succeeds; two makes the fresh session fail the same way, which is
    /// the misclassification, where the prompt itself is being rejected and no
    /// fresh session helps.
    rejections: RefCell<u32>,
    /// How many upcoming prompts fail with an error that is *not* a lost
    /// session, which is every ordinary agent failure. No fresh session is
    /// opened for these: redelivery retries on the session the conversation has.
    refusals: RefCell<u32>,
    /// How many upcoming session creations fail. Models an agent that has
    /// stopped issuing sessions, which is what turns a suspected lost session
    /// into a dead end rather than a repair.
    creation_failures: RefCell<u32>,
    /// How many upcoming turns end without streaming any text. A real agent
    /// does this when it acts only through tool calls.
    silent_turns: RefCell<u32>,
    /// A KV bucket to drop once the next prompt has answered. The pipeline reads
    /// the conversation, prompts, then writes the pointer, so a prompt is the
    /// only place from which the write can be failed without also failing the
    /// read that precedes it.
    bucket_to_drop: RefCell<Option<(async_nats::jetstream::Context, String)>>,
    /// The same, but dropped once the next session has been minted. The pipeline
    /// records a brand new session before it prompts, so that write can only be
    /// failed from inside the creation it follows.
    bucket_to_drop_on_creation: RefCell<Option<(async_nats::jetstream::Context, String)>>,
    /// Prompts whose text matches wait here until released, which is how a
    /// scenario keeps one turn running while it watches what else happens.
    holds: RefCell<Vec<(String, Rc<tokio::sync::Notify>)>>,
    /// How long every turn takes, for scenarios about turns outliving `ack_wait`.
    turn_time: Cell<std::time::Duration>,
    /// Where a turn pauses in its reply (a byte offset), and for how long, for
    /// scenarios about a reply shown while it is being written. A failing turn
    /// pauses there before failing.
    preamble: Cell<Option<(usize, std::time::Duration)>>,
    /// A tool the next turn runs before it writes anything, and how long it runs, for
    /// scenarios about showing what the agent is doing.
    tool: RefCell<Option<(String, std::time::Duration)>>,
}

/// Take away the bucket a scheduled failure needs, if one is scheduled. Dropping
/// the bucket is how a KV write is made to fail against a real server.
async fn drop_scheduled_bucket(scheduled: &RefCell<Option<(async_nats::jetstream::Context, String)>>) {
    let dropped = scheduled.borrow_mut().take();
    if let Some((js, bucket)) = dropped {
        js.delete_key_value(&bucket).await.expect("drop the KV bucket");
    }
}

/// Consume one use of a scripted behaviour.
fn scripted(counter: &RefCell<u32>) -> bool {
    let mut left = counter.borrow_mut();
    let scripted = *left > 0;
    *left = left.saturating_sub(1);
    scripted
}

impl FakePort {
    fn new(renderer: Rc<BufferedRenderClient>, reply: &str) -> Self {
        Self {
            renderer,
            reply: reply.to_string(),
            sessions_created: RefCell::new(0),
            prompted: RefCell::new(Vec::new()),
            attached: RefCell::new(Vec::new()),
            released: RefCell::new(Vec::new()),
            rejections: RefCell::new(0),
            refusals: RefCell::new(0),
            creation_failures: RefCell::new(0),
            silent_turns: RefCell::new(0),
            bucket_to_drop: RefCell::new(None),
            bucket_to_drop_on_creation: RefCell::new(None),
            holds: RefCell::new(Vec::new()),
            turn_time: Cell::new(std::time::Duration::ZERO),
            preamble: Cell::new(None),
            tool: RefCell::new(None),
        }
    }

    /// Hold every prompt with this text until the returned handle is notified.
    fn hold_prompt(&self, text: &str) -> Rc<tokio::sync::Notify> {
        let release = Rc::new(tokio::sync::Notify::new());
        self.holds.borrow_mut().push((text.to_string(), release.clone()));
        release
    }

    fn reject_next_prompts(&self, count: u32) {
        *self.rejections.borrow_mut() = count;
    }

    fn refuse_next_prompts(&self, count: u32) {
        *self.refusals.borrow_mut() = count;
    }

    fn fail_next_session_creations(&self, count: u32) {
        *self.creation_failures.borrow_mut() = count;
    }

    fn stay_silent_for_next_turns(&self, count: u32) {
        *self.silent_turns.borrow_mut() = count;
    }

    fn drop_bucket_after_next_reply(&self, js: &async_nats::jetstream::Context, bucket: &str) {
        *self.bucket_to_drop.borrow_mut() = Some((js.clone(), bucket.to_string()));
    }

    fn drop_bucket_after_next_session(&self, js: &async_nats::jetstream::Context, bucket: &str) {
        *self.bucket_to_drop_on_creation.borrow_mut() = Some((js.clone(), bucket.to_string()));
    }

    async fn stream(&self, session: &AgentSessionId, text: &str) {
        self.notify(
            session,
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
                text.to_string(),
            )))),
        )
        .await;
    }

    async fn notify(&self, session: &AgentSessionId, update: SessionUpdate) {
        self.renderer
            .session_notification(SessionNotification::new(session.as_str().to_string(), update))
            .await
            .expect("renderer accepts notification");
    }
}

impl trogon_channel::AgentPort for FakePort {
    type Error = FakeError;

    async fn create_session(
        &self,
        _conversation: &trogon_channel::ConversationRecord,
    ) -> Result<AgentSessionId, Self::Error> {
        if scripted(&self.creation_failures) {
            return Err(FakeError { session_lost: false });
        }
        *self.sessions_created.borrow_mut() += 1;
        let session = AgentSessionId::new(format!("sess-{}", self.sessions_created.borrow())).expect("session id");
        drop_scheduled_bucket(&self.bucket_to_drop_on_creation).await;
        Ok(session)
    }

    async fn prompt(&self, session: &AgentSessionId, event: &InboundEvent) -> Result<PromptOutcome, Self::Error> {
        self.prompted
            .borrow_mut()
            .push((session.as_str().to_string(), event.text.clone().unwrap_or_default()));
        self.attached.borrow_mut().push(
            event
                .attachments
                .iter()
                .map(|attachment| attachment.platform_ref.as_str().to_string())
                .collect(),
        );

        let hold = self
            .holds
            .borrow()
            .iter()
            .find(|(text, _)| event.text.as_deref() == Some(text))
            .map(|(_, release)| release.clone());
        if let Some(release) = hold {
            release.notified().await;
        }
        tokio::time::sleep(self.turn_time.get()).await;
        let tool = self.tool.borrow_mut().take();
        if let Some((title, runs_for)) = tool {
            self.notify(
                session,
                SessionUpdate::ToolCall(agent_client_protocol::v1::schema::ToolCall::new("tool-1", title)),
            )
            .await;
            tokio::time::sleep(runs_for).await;
            self.notify(
                session,
                SessionUpdate::ToolCallUpdate(agent_client_protocol::v1::schema::ToolCallUpdate::new(
                    "tool-1",
                    agent_client_protocol::v1::schema::ToolCallUpdateFields::new()
                        .status(agent_client_protocol::v1::schema::ToolCallStatus::Completed),
                )),
            )
            .await;
        }
        let mut rest = self.reply.as_str();
        if let Some((split, pause)) = self.preamble.get() {
            self.stream(session, &self.reply[..split]).await;
            tokio::time::sleep(pause).await;
            rest = &self.reply[split..];
        }

        // A real agent streams some text before the turn fails, so pipeline
        // tests catch a leftover buffer surviving into redelivery.
        if scripted(&self.rejections) {
            self.stream(session, "partial-").await;
            return Err(FakeError { session_lost: true });
        }
        if scripted(&self.refusals) {
            self.stream(session, "partial-").await;
            return Err(FakeError { session_lost: false });
        }
        if scripted(&self.silent_turns) {
            return Ok(PromptOutcome::Completed);
        }

        self.stream(session, rest).await;
        drop_scheduled_bucket(&self.bucket_to_drop).await;
        Ok(PromptOutcome::Completed)
    }

    async fn cancel(&self, _session: &AgentSessionId) -> Result<(), Self::Error> {
        Ok(())
    }

    async fn release_session(&self, session: &AgentSessionId, reason: ReleaseReason) -> SessionRelease {
        self.released.borrow_mut().push((session.as_str().to_string(), reason));
        SessionRelease {
            cancelled: ReleaseStep::Done,
            closed: ReleaseStep::Done,
        }
    }
}

struct FakeOutbound {
    typing: RefCell<u32>,
    sent: RefCell<Vec<(i64, String)>>,
    /// Each edit as the message it replaced (its index in `sent`) and the text.
    edits: RefCell<Vec<(usize, String)>>,
    /// How often a reply being written is shown. An hour by default, so a
    /// scenario that is not about streaming sees each reply sent whole.
    edit_interval: Cell<std::time::Duration>,
}

impl Default for FakeOutbound {
    fn default() -> Self {
        Self {
            typing: RefCell::default(),
            sent: RefCell::default(),
            edits: RefCell::default(),
            edit_interval: Cell::new(std::time::Duration::from_secs(3600)),
        }
    }
}

impl SendTyping<i64> for FakeOutbound {
    type Error = std::convert::Infallible;
    type Output = ();

    async fn typing(&self, _chat_id: i64) -> Result<Self::Output, Self::Error> {
        *self.typing.borrow_mut() += 1;
        Ok(())
    }
}

impl SendText<i64> for FakeOutbound {
    type Error = std::convert::Infallible;
    type Message = usize;

    async fn send_text(&self, chat_id: i64, text: &str) -> Result<Self::Message, Self::Error> {
        let mut sent = self.sent.borrow_mut();
        sent.push((chat_id, text.to_string()));
        Ok(sent.len() - 1)
    }

    fn chunks<'t>(&self, text: &'t str) -> Vec<&'t str> {
        chunk_utf16(text, TEXT_CHUNK_LIMIT)
    }
}

impl EditText<i64> for FakeOutbound {
    type Edited = ();

    async fn edit_text(&self, _chat_id: i64, sent: &usize, text: &str) -> Result<Self::Edited, Self::Error> {
        self.edits.borrow_mut().push((*sent, text.to_string()));
        Ok(())
    }

    fn edit_interval(&self) -> std::time::Duration {
        self.edit_interval.get()
    }
}

fn raw_update(update_id: u64, chat_id: i64, user_id: u64, text: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "update_id": update_id,
        "message": {
            "message_id": update_id,
            "date": 1_700_000_000,
            "chat": { "id": chat_id, "type": "private", "first_name": "Test" },
            "from": { "id": user_id, "is_bot": false, "first_name": "Test" },
            "text": text,
        }
    }))
    .expect("serialize update")
}

/// A photo with no caption: a file and nothing said about it.
fn raw_photo_update(update_id: u64, chat_id: i64, user_id: u64) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "update_id": update_id,
        "message": {
            "message_id": update_id,
            "date": 1_700_000_000,
            "chat": { "id": chat_id, "type": "private", "first_name": "Test" },
            "from": { "id": user_id, "is_bot": false, "first_name": "Test" },
            "photo": [{
                "file_id": "photo-file-id",
                "file_unique_id": "photo-unique-id",
                "width": 320,
                "height": 320,
                "file_size": 3452,
            }],
        }
    }))
    .expect("serialize update")
}

/// One photo of the album `album`, which Telegram sends as a message of its own.
/// A caption goes on one of them.
fn raw_album_update(update_id: u64, chat_id: i64, album: &str, caption: Option<&str>) -> Vec<u8> {
    let mut message = serde_json::json!({
        "message_id": update_id,
        "date": 1_700_000_000,
        "chat": { "id": chat_id, "type": "private", "first_name": "Test" },
        "from": { "id": chat_id, "is_bot": false, "first_name": "Test" },
        "media_group_id": album,
        "photo": [{
            "file_id": format!("photo-{update_id}"),
            "file_unique_id": format!("unique-{update_id}"),
            "width": 320,
            "height": 320,
            "file_size": 3452,
        }],
    });
    if let Some(caption) = caption {
        message["caption"] = serde_json::json!(caption);
    }
    serde_json::to_vec(&serde_json::json!({ "update_id": update_id, "message": message })).expect("serialize update")
}

/// A group message, where the chat and the speaker are two different endpoints.
/// That split is the whole reason `sender_is_authorized` exists: authorizing a
/// group chat authorizes everyone who can post in it.
fn raw_group_update(update_id: u64, chat_id: i64, user_id: u64, text: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "update_id": update_id,
        "message": {
            "message_id": update_id,
            "date": 1_700_000_000,
            "chat": { "id": chat_id, "type": "group", "title": "Team" },
            "from": { "id": user_id, "is_bot": false, "first_name": "Test" },
            "text": text,
        }
    }))
    .expect("serialize update")
}

/// An update kind the bridge does not carry. Kept whole on the raw stream, but
/// nothing downstream of `parse` ever sees it.
fn raw_edit(update_id: u64, chat_id: i64, user_id: u64, text: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "update_id": update_id,
        "edited_message": {
            "message_id": update_id,
            "date": 1_700_000_000,
            "edit_date": 1_700_000_001,
            "chat": { "id": chat_id, "type": "private", "first_name": "Test" },
            "from": { "id": user_id, "is_bot": false, "first_name": "Test" },
            "text": text,
        }
    }))
    .expect("serialize update")
}

/// The next message off the stream. Taken one at a time rather than in a loop
/// so a scenario can change the agent's behaviour between messages.
async fn next_message<S, E>(messages: &mut S) -> async_nats::jetstream::Message
where
    S: futures::Stream<Item = Result<async_nats::jetstream::Message, E>> + Unpin,
    E: std::fmt::Debug,
{
    messages.next().await.expect("stream yields").expect("message received")
}

/// Consumer state once its acks have landed. `msg.ack()` does not wait for the
/// server, so a snapshot taken the instant the pipeline returns can still show
/// the last message pending. `ack_pending` is what the caller expects to remain
/// outstanding: zero when everything was acked, and one per message the pipeline
/// deliberately left for redelivery.
async fn settled_consumer_info(
    stream: &async_nats::jetstream::stream::Stream,
    consumer: &str,
    ack_pending: u64,
) -> async_nats::jetstream::consumer::Info {
    for _ in 0..40 {
        let info = stream.consumer_info(consumer).await.expect("consumer info");
        if info.num_ack_pending as u64 == ack_pending && info.num_pending == 0 {
            return info;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    stream.consumer_info(consumer).await.expect("consumer info")
}

/// A resolver for scenarios whose updates carry no claim headers, so nothing is
/// ever redeemed through it. Mock-backed rather than bucket-backed to keep those
/// scenarios off the object store.
fn unclaimed_resolver() -> ClaimResolver<MockObjectStore> {
    ClaimResolver::new(ClaimBucketBinding::for_test(
        MockObjectStore::new(),
        ClaimBucket::default(),
    ))
}

/// The bucket the gateway offloads oversized bodies into, opened the way the
/// bridge opens it. Provisioned here because in a deployment the gateway has
/// already done so.
async fn claim_resolver(js: &async_nats::jetstream::Context) -> ClaimResolver<NatsObjectStore> {
    NatsObjectStore::provision_claim_bucket(js, ClaimBucket::default(), ClaimRetention::EventSourced)
        .await
        .expect("provision claim bucket");
    ClaimResolver::new(
        NatsObjectStore::bind_claim_bucket(js, ClaimBucket::default())
            .await
            .expect("bind claim bucket"),
    )
}

/// End to end against a real NATS: gateway-shaped raw updates in, identity
/// gate, conversation + session KV, prompt, rendered reply out, and the reset
/// command that rotates the session under a stable conversation. One container
/// for the whole scenario.
#[tokio::test]
async fn pipeline_routes_gateway_updates_to_the_agent_and_back() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    js.create_stream(async_nats::jetstream::stream::Config {
        name: "TELEGRAM".to_string(),
        subjects: vec!["telegram.>".to_string()],
        ..Default::default()
    })
    .await
    .expect("create TELEGRAM stream");

    let store = ChannelStore::ensure(&js, "test").await.expect("ensure buckets");
    let principal = PrincipalId::new("telegram-42").expect("principal");
    let endpoint = Endpoint::new("telegram", "mybot", "42").expect("endpoint");
    store
        .link_endpoint(&principal, &PrincipalRecord::default(), &endpoint)
        .await
        .expect("seed principal");

    for (update_id, chat, user, text) in [
        (1u64, 99i64, 99u64, "intruder"),
        (2, 42, 42, "hello"),
        (3, 42, 42, "again"),
        (4, 42, 42, "/new"),
        (5, 42, 42, "keep going"),
        (6, 42, 42, "/reset finish up"),
    ] {
        js.publish("telegram.message", raw_update(update_id, chat, user, text).into())
            .await
            .expect("publish")
            .await
            .expect("ack");
    }

    let stream = js.get_stream("TELEGRAM").await.expect("get stream");
    let consumer = stream
        .get_or_create_consumer(
            "bridge-test",
            async_nats::jetstream::consumer::pull::Config {
                durable_name: Some("bridge-test".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");

    let renderer = Rc::new(BufferedRenderClient::new());
    let port = FakePort::new(renderer.clone(), "hi there");
    let outbound = FakeOutbound::default();
    let triggers = CommandTriggers::default();
    let account = bridge_account();
    let agent_id = configured_agent();
    let claims = unclaimed_resolver();
    let pipeline = Pipeline {
        store: &store,
        port: &port,
        renderer: renderer.as_ref(),
        inbound: &TelegramDecoder {
            account: &account,
            triggers: &triggers,
        },
        outbound: &outbound,
        claims: &claims,
        account: &account,
        agent_id: &agent_id,
        ids: &UuidV7Generator,
        group_admission: channel_acp_port::GroupAdmission::default(),
    };

    for _ in 0..6 {
        let msg = next_message(&mut messages).await;
        pipeline.handle_message(&msg).await.expect("handled");
    }

    // The unauthorized endpoint never reached the agent and got no reply.
    let intruder_endpoint = Endpoint::new("telegram", "mybot", "99").expect("endpoint");
    assert!(
        store
            .conversation_for(&trogon_channel::ConversationKey::chat(&intruder_endpoint))
            .await
            .expect("kv read")
            .is_none()
    );

    // Consecutive messages share a session; each reset mints the next one, and
    // the text after a trigger is prompted rather than forwarded verbatim.
    assert_eq!(*port.sessions_created.borrow(), 3);
    assert_eq!(
        *port.prompted.borrow(),
        vec![
            ("sess-1".to_string(), "hello".to_string()),
            ("sess-1".to_string(), "again".to_string()),
            ("sess-2".to_string(), "keep going".to_string()),
            ("sess-3".to_string(), "finish up".to_string()),
        ]
    );
    assert_eq!(
        *port.released.borrow(),
        vec![
            ("sess-1".to_string(), ReleaseReason::NewSession),
            ("sess-2".to_string(), ReleaseReason::NewSession),
        ]
    );

    // The conversation and its principal outlive every session rotation.
    let (_, record) = store
        .conversation_for(&trogon_channel::ConversationKey::chat(&endpoint))
        .await
        .expect("kv read")
        .expect("conversation exists");
    assert_eq!(record.principal, principal);
    assert_eq!(
        record.current_session.as_ref().map(AgentSessionId::as_str),
        Some("sess-3")
    );

    assert_eq!(*outbound.typing.borrow(), 4);
    assert_eq!(
        *outbound.sent.borrow(),
        vec![
            (42, "hi there".to_string()),
            (42, "hi there".to_string()),
            (42, "Started a new session.".to_string()),
            (42, "hi there".to_string()),
            (42, "hi there".to_string()),
        ]
    );

    // Everything acked: nothing left pending for redelivery.
    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(info.num_ack_pending, 0);
    assert_eq!(info.num_pending, 0);
}

/// An update the gateway had to offload still reaches the agent. The gateway
/// publishes through `ClaimCheckPublisher`, so a body over the NATS max payload
/// arrives on the stream as an empty payload plus claim headers, and a consumer
/// that deserializes the payload sees zero bytes. Published here through the
/// same publisher the gateway uses, with the threshold driven to zero so every
/// body takes that path.
#[tokio::test]
async fn pipeline_redeems_a_claim_checked_update() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    js.create_stream(async_nats::jetstream::stream::Config {
        name: "TELEGRAM".to_string(),
        subjects: vec!["telegram.>".to_string()],
        ..Default::default()
    })
    .await
    .expect("create TELEGRAM stream");

    let store = ChannelStore::ensure(&js, "test").await.expect("ensure buckets");
    let principal = PrincipalId::new("telegram-42").expect("principal");
    let endpoint = Endpoint::new("telegram", "mybot", "42").expect("endpoint");
    store
        .link_endpoint(&principal, &PrincipalRecord::default(), &endpoint)
        .await
        .expect("seed principal");

    let claims = claim_resolver(&js).await;
    let gateway = ClaimCheckPublisher::new(
        NatsJetStreamClient::new(js.clone()),
        NatsObjectStore::bind_claim_bucket(&js, ClaimBucket::default())
            .await
            .expect("bind claim bucket"),
        MaxPayload::from_server_limit(0),
    );
    let outcome = gateway
        .publish_event(
            "telegram.message".to_string(),
            async_nats::HeaderMap::new(),
            raw_update(1, 42, 42, "hello from a big body").into(),
            std::time::Duration::from_secs(5),
        )
        .await;
    assert!(outcome.is_ok(), "gateway publish failed: {outcome:?}");

    let stream = js.get_stream("TELEGRAM").await.expect("get stream");
    let consumer = stream
        .get_or_create_consumer(
            "bridge-test",
            async_nats::jetstream::consumer::pull::Config {
                durable_name: Some("bridge-test".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");

    let renderer = Rc::new(BufferedRenderClient::new());
    let port = FakePort::new(renderer.clone(), "hi there");
    let outbound = FakeOutbound::default();
    let triggers = CommandTriggers::default();
    let account = bridge_account();
    let agent_id = configured_agent();
    let pipeline = Pipeline {
        store: &store,
        port: &port,
        renderer: renderer.as_ref(),
        inbound: &TelegramDecoder {
            account: &account,
            triggers: &triggers,
        },
        outbound: &outbound,
        claims: &claims,
        account: &account,
        agent_id: &agent_id,
        ids: &UuidV7Generator,
        group_admission: channel_acp_port::GroupAdmission::default(),
    };

    let msg = next_message(&mut messages).await;
    // The premise of the test: parsing what arrived would have failed.
    assert!(msg.payload.is_empty());
    pipeline.handle_message(&msg).await.expect("handled");

    assert_eq!(
        *port.prompted.borrow(),
        vec![("sess-1".to_string(), "hello from a big body".to_string())]
    );
    assert_eq!(*outbound.sent.borrow(), vec![(42, "hi there".to_string())]);

    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(info.num_ack_pending, 0);
    assert_eq!(info.num_pending, 0);
}

/// A claim that cannot be redeemed is left for redelivery instead of acked.
/// Dropping it would be permanent, and the payload alone carries no sign that
/// anything was lost.
#[tokio::test]
async fn pipeline_leaves_an_unredeemable_claim_unacked() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    js.create_stream(async_nats::jetstream::stream::Config {
        name: "TELEGRAM".to_string(),
        subjects: vec!["telegram.>".to_string()],
        ..Default::default()
    })
    .await
    .expect("create TELEGRAM stream");

    let store = ChannelStore::ensure(&js, "test").await.expect("ensure buckets");
    let claims = claim_resolver(&js).await;
    let gateway = ClaimCheckPublisher::new(
        NatsJetStreamClient::new(js.clone()),
        NatsObjectStore::bind_claim_bucket(&js, ClaimBucket::default())
            .await
            .expect("bind claim bucket"),
        MaxPayload::from_server_limit(0),
    );
    let outcome = gateway
        .publish_event(
            "telegram.message".to_string(),
            async_nats::HeaderMap::new(),
            raw_update(1, 42, 42, "hello").into(),
            std::time::Duration::from_secs(5),
        )
        .await;
    assert!(outcome.is_ok(), "gateway publish failed: {outcome:?}");

    // Simulates an object expired or never written: the claim survives, the
    // bytes do not.
    js.delete_object_store(DEFAULT_CLAIM_BUCKET)
        .await
        .expect("drop claim bucket");
    js.create_object_store(async_nats::jetstream::object_store::Config {
        bucket: DEFAULT_CLAIM_BUCKET.to_string(),
        ..Default::default()
    })
    .await
    .expect("recreate claim bucket");

    let stream = js.get_stream("TELEGRAM").await.expect("get stream");
    let consumer = stream
        .get_or_create_consumer(
            "bridge-test",
            async_nats::jetstream::consumer::pull::Config {
                durable_name: Some("bridge-test".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");

    let renderer = Rc::new(BufferedRenderClient::new());
    let port = FakePort::new(renderer.clone(), "hi there");
    let outbound = FakeOutbound::default();
    let triggers = CommandTriggers::default();
    let account = bridge_account();
    let agent_id = configured_agent();
    let pipeline = Pipeline {
        store: &store,
        port: &port,
        renderer: renderer.as_ref(),
        inbound: &TelegramDecoder {
            account: &account,
            triggers: &triggers,
        },
        outbound: &outbound,
        claims: &claims,
        account: &account,
        agent_id: &agent_id,
        ids: &UuidV7Generator,
        group_admission: channel_acp_port::GroupAdmission::default(),
    };

    let msg = next_message(&mut messages).await;
    assert!(pipeline.handle_message(&msg).await.is_err(), "must not be acked");

    // Where the failure came from: the claim never resolved, so the agent was
    // never reached.
    assert!(port.prompted.borrow().is_empty());
    assert!(outbound.sent.borrow().is_empty());

    let info = stream.consumer_info("bridge-test").await.expect("consumer info");
    assert_eq!(info.num_ack_pending, 1);
}

/// A suspected lost session is repaired without betting the conversation on the
/// suspicion. "Session lost" is a guess drawn from an error code that also
/// covers ordinary rejections, so the fresh session has to answer before the
/// conversation points at it: a prompt the agent simply refuses must leave the
/// conversation on the session it already had, with its history, rather than
/// rotating it onto a new one and failing anyway. One container for the whole
/// scenario.
#[tokio::test]
async fn pipeline_keeps_the_session_when_a_fresh_one_fails_the_same_way() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    js.create_stream(async_nats::jetstream::stream::Config {
        name: "TELEGRAM".to_string(),
        subjects: vec!["telegram.>".to_string()],
        ..Default::default()
    })
    .await
    .expect("create TELEGRAM stream");

    let store = ChannelStore::ensure(&js, "test").await.expect("ensure buckets");
    let principal = PrincipalId::new("telegram-42").expect("principal");
    let endpoint = Endpoint::new("telegram", "mybot", "42").expect("endpoint");
    store
        .link_endpoint(&principal, &PrincipalRecord::default(), &endpoint)
        .await
        .expect("seed principal");

    for (update_id, text) in [(1u64, "hello"), (2, "refused"), (3, "after"), (4, "recover")] {
        js.publish("telegram.message", raw_update(update_id, 42, 42, text).into())
            .await
            .expect("publish")
            .await
            .expect("ack");
    }

    let stream = js.get_stream("TELEGRAM").await.expect("get stream");
    let consumer = stream
        .get_or_create_consumer(
            "bridge-test",
            async_nats::jetstream::consumer::pull::Config {
                durable_name: Some("bridge-test".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");

    let renderer = Rc::new(BufferedRenderClient::new());
    let port = FakePort::new(renderer.clone(), "hi there");
    let outbound = FakeOutbound::default();
    let triggers = CommandTriggers::default();
    let account = bridge_account();
    let agent_id = configured_agent();
    let claims = unclaimed_resolver();
    let pipeline = Pipeline {
        store: &store,
        port: &port,
        renderer: renderer.as_ref(),
        inbound: &TelegramDecoder {
            account: &account,
            triggers: &triggers,
        },
        outbound: &outbound,
        claims: &claims,
        account: &account,
        agent_id: &agent_id,
        ids: &UuidV7Generator,
        group_admission: channel_acp_port::GroupAdmission::default(),
    };

    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");
    let session_before = store
        .conversation_for(&trogon_channel::ConversationKey::chat(&endpoint))
        .await
        .expect("kv read")
        .expect("conversation exists")
        .1
        .current_session;
    assert_eq!(session_before.as_ref().map(AgentSessionId::as_str), Some("sess-1"));

    // Both the original session and the fresh one reject this prompt, which is
    // what an ordinary rejection misread as a lost session looks like.
    port.reject_next_prompts(2);
    assert!(
        pipeline
            .handle_message(&next_message(&mut messages).await)
            .await
            .is_err(),
        "a prompt the agent will not answer must not be acked"
    );

    // The point of the test: the conversation still holds the session it had,
    // and the session nobody got to use was handed back.
    let (_, record) = store
        .conversation_for(&trogon_channel::ConversationKey::chat(&endpoint))
        .await
        .expect("kv read")
        .expect("conversation exists");
    assert_eq!(record.current_session, session_before);
    assert_eq!(
        *port.released.borrow(),
        vec![("sess-2".to_string(), ReleaseReason::RepairFailed)]
    );

    // So the next message continues on it rather than starting over.
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");

    // A session the agent really has forgotten is still repaired: the fresh one
    // answers, so the conversation moves onto it.
    port.reject_next_prompts(1);
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");

    assert_eq!(*port.sessions_created.borrow(), 3);
    assert_eq!(
        *port.prompted.borrow(),
        vec![
            ("sess-1".to_string(), "hello".to_string()),
            ("sess-1".to_string(), "refused".to_string()),
            ("sess-2".to_string(), "refused".to_string()),
            ("sess-1".to_string(), "after".to_string()),
            ("sess-1".to_string(), "recover".to_string()),
            ("sess-3".to_string(), "recover".to_string()),
        ]
    );
    let (_, record) = store
        .conversation_for(&trogon_channel::ConversationKey::chat(&endpoint))
        .await
        .expect("kv read")
        .expect("conversation exists");
    assert_eq!(
        record.current_session.as_ref().map(AgentSessionId::as_str),
        Some("sess-3")
    );

    // The replaced session is handed back too. `is_session_lost` is a guess, so
    // the agent may still have had `sess-1`; without this a wrong guess orphans
    // a live session that nothing points at any more.
    assert_eq!(
        *port.released.borrow(),
        vec![
            ("sess-2".to_string(), ReleaseReason::RepairFailed),
            ("sess-1".to_string(), ReleaseReason::Replaced),
        ]
    );

    assert_eq!(*outbound.typing.borrow(), 4);
    assert_eq!(
        *outbound.sent.borrow(),
        vec![
            (42, "hi there".to_string()),
            (42, "hi there".to_string()),
            (42, "hi there".to_string()),
        ]
    );

    // The rejected message is left for redelivery, so the prompt is retried
    // instead of lost to a rotation that did not help. Outbound replies stay
    // clean: any partial text streamed before the failure was discarded rather
    // than joined onto the next successful turn.
    let info = settled_consumer_info(&stream, "bridge-test", 1).await;
    assert_eq!(info.num_ack_pending, 1);
    assert_eq!(info.num_pending, 0);
}

/// A fresh session that answered but could not be recorded is handed back rather
/// than left open. The write is what makes the rotation real, so once it fails
/// the conversation still names the old session and every later repair mints its
/// own id: nothing will ever read that reply or release that session. Without
/// the cleanup each redelivery of one message leaves the agent holding one more.
#[tokio::test]
async fn pipeline_hands_back_a_fresh_session_it_could_not_record() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    js.create_stream(async_nats::jetstream::stream::Config {
        name: "TELEGRAM".to_string(),
        subjects: vec!["telegram.>".to_string()],
        ..Default::default()
    })
    .await
    .expect("create TELEGRAM stream");

    let store = ChannelStore::ensure(&js, "test").await.expect("ensure buckets");
    let principal = PrincipalId::new("telegram-42").expect("principal");
    let endpoint = Endpoint::new("telegram", "mybot", "42").expect("endpoint");
    store
        .link_endpoint(&principal, &PrincipalRecord::default(), &endpoint)
        .await
        .expect("seed principal");

    for (update_id, text) in [(1u64, "hello"), (2, "rotate")] {
        js.publish("telegram.message", raw_update(update_id, 42, 42, text).into())
            .await
            .expect("publish")
            .await
            .expect("ack");
    }

    let stream = js.get_stream("TELEGRAM").await.expect("get stream");
    let consumer = stream
        .get_or_create_consumer(
            "bridge-test",
            async_nats::jetstream::consumer::pull::Config {
                durable_name: Some("bridge-test".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");

    let renderer = Rc::new(BufferedRenderClient::new());
    let port = FakePort::new(renderer.clone(), "hi there");
    let outbound = FakeOutbound::default();
    let triggers = CommandTriggers::default();
    let account = bridge_account();
    let agent_id = configured_agent();
    let claims = unclaimed_resolver();
    let pipeline = Pipeline {
        store: &store,
        port: &port,
        renderer: renderer.as_ref(),
        inbound: &TelegramDecoder {
            account: &account,
            triggers: &triggers,
        },
        outbound: &outbound,
        claims: &claims,
        account: &account,
        agent_id: &agent_id,
        ids: &UuidV7Generator,
        group_admission: channel_acp_port::GroupAdmission::default(),
    };

    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");

    // The old session looks lost, the fresh one answers, and the bucket the
    // pointer lives in disappears in between.
    port.reject_next_prompts(1);
    port.drop_bucket_after_next_reply(&js, "channel_conversations_test");
    let error = pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect_err("the pointer write must fail");
    assert!(
        matches!(error, PipelineError::Store(_)),
        "the store failure must surface, got {error:?}"
    );

    assert_eq!(
        *port.released.borrow(),
        vec![("sess-2".to_string(), ReleaseReason::Unrecorded)],
        "a session nothing points at must be handed back"
    );
    for session in ["sess-1", "sess-2"] {
        assert_eq!(
            renderer.take_buffer(session),
            None,
            "{session} kept a reply nothing will ever send"
        );
    }
    assert_eq!(
        *outbound.sent.borrow(),
        vec![(42, "hi there".to_string())],
        "only the turn that was recorded may reach the chat"
    );

    let info = settled_consumer_info(&stream, "bridge-test", 1).await;
    assert_eq!(info.num_ack_pending, 1);
}

/// The same cleanup for a conversation's very first session, which reaches the
/// pointer write by another route: no repair, no prompt yet, just a session minted
/// for a conversation that has none. If that write fails, redelivery mints another
/// and no turn can ever name this one, so each retry would leave one more session
/// open at the agent.
#[tokio::test]
async fn pipeline_hands_back_a_first_session_it_could_not_record() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    js.create_stream(async_nats::jetstream::stream::Config {
        name: "TELEGRAM".to_string(),
        subjects: vec!["telegram.>".to_string()],
        ..Default::default()
    })
    .await
    .expect("create TELEGRAM stream");

    let store = ChannelStore::ensure(&js, "test").await.expect("ensure buckets");
    let principal = PrincipalId::new("telegram-42").expect("principal");
    let endpoint = Endpoint::new("telegram", "mybot", "42").expect("endpoint");
    store
        .link_endpoint(&principal, &PrincipalRecord::default(), &endpoint)
        .await
        .expect("seed principal");

    js.publish("telegram.message", raw_update(1, 42, 42, "hello").into())
        .await
        .expect("publish")
        .await
        .expect("ack");

    let stream = js.get_stream("TELEGRAM").await.expect("get stream");
    let consumer = stream
        .get_or_create_consumer(
            "bridge-test",
            async_nats::jetstream::consumer::pull::Config {
                durable_name: Some("bridge-test".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");

    let renderer = Rc::new(BufferedRenderClient::new());
    let port = FakePort::new(renderer.clone(), "hi there");
    let outbound = FakeOutbound::default();
    let triggers = CommandTriggers::default();
    let account = bridge_account();
    let agent_id = configured_agent();
    let claims = unclaimed_resolver();
    let pipeline = Pipeline {
        store: &store,
        port: &port,
        renderer: renderer.as_ref(),
        inbound: &TelegramDecoder {
            account: &account,
            triggers: &triggers,
        },
        outbound: &outbound,
        claims: &claims,
        account: &account,
        agent_id: &agent_id,
        ids: &UuidV7Generator,
        group_admission: channel_acp_port::GroupAdmission::default(),
    };

    // The conversation is created, the session is minted, and the bucket the
    // pointer lives in disappears in between.
    port.drop_bucket_after_next_session(&js, "channel_conversations_test");
    let error = pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect_err("the pointer write must fail");
    assert!(
        matches!(error, PipelineError::Store(_)),
        "the store failure must surface, got {error:?}"
    );

    assert_eq!(
        *port.released.borrow(),
        vec![("sess-1".to_string(), ReleaseReason::Unrecorded)],
        "a session the conversation never recorded must be handed back"
    );
    assert!(
        port.prompted.borrow().is_empty(),
        "the turn must not reach the agent on a session the conversation does not have"
    );
    assert!(outbound.sent.borrow().is_empty(), "nothing may reach the chat");

    let info = settled_consumer_info(&stream, "bridge-test", 1).await;
    assert_eq!(info.num_ack_pending, 1);
}

/// Everything the bridge cannot act on is acked and dropped rather than left to
/// redeliver: none of it will parse, authorize, or route any better the second
/// time, so redelivering it would wedge the consumer behind a message that can
/// never succeed. One container for the whole scenario.
#[tokio::test]
async fn pipeline_acks_and_drops_what_no_redelivery_would_fix() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    js.create_stream(async_nats::jetstream::stream::Config {
        name: "TELEGRAM".to_string(),
        subjects: vec!["telegram.>".to_string()],
        ..Default::default()
    })
    .await
    .expect("create TELEGRAM stream");

    let store = ChannelStore::ensure(&js, "test").await.expect("ensure buckets");
    let principal = PrincipalId::new("telegram-42").expect("principal");
    let endpoint = Endpoint::new("telegram", "mybot", "42").expect("endpoint");
    let group = Endpoint::new("telegram", "mybot", "-1001").expect("group endpoint");
    for linked in [&endpoint, &group] {
        store
            .link_endpoint(&principal, &PrincipalRecord::default(), linked)
            .await
            .expect("seed principal");
    }

    // Not JSON at all: the gateway carries raw bodies, so a malformed one reaches
    // the bridge intact and no amount of retrying will make it parse.
    js.publish("telegram.message", b"not a telegram update".to_vec().into())
        .await
        .expect("publish")
        .await
        .expect("ack");
    for body in [
        // An update kind the bridge does not carry.
        raw_edit(2, 42, 42, "edited"),
        // A reset before this endpoint has ever had a session.
        raw_update(3, 42, 42, "/new"),
        // A group member the chat authorizes but the store does not know: the
        // command is refused, and since the trigger was the whole message there
        // is nothing left to forward to the agent.
        raw_group_update(4, -1001, 777, "/new"),
    ] {
        js.publish("telegram.message", body.into())
            .await
            .expect("publish")
            .await
            .expect("ack");
    }

    let stream = js.get_stream("TELEGRAM").await.expect("get stream");
    let consumer = stream
        .get_or_create_consumer(
            "bridge-test",
            async_nats::jetstream::consumer::pull::Config {
                durable_name: Some("bridge-test".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");

    let renderer = Rc::new(BufferedRenderClient::new());
    let port = FakePort::new(renderer.clone(), "hi there");
    let outbound = FakeOutbound::default();
    let triggers = CommandTriggers::default();
    let account = bridge_account();
    let agent_id = configured_agent();
    let claims = unclaimed_resolver();
    let pipeline = Pipeline {
        store: &store,
        port: &port,
        renderer: renderer.as_ref(),
        inbound: &TelegramDecoder {
            account: &account,
            triggers: &triggers,
        },
        outbound: &outbound,
        claims: &claims,
        account: &account,
        agent_id: &agent_id,
        ids: &UuidV7Generator,
        group_admission: channel_acp_port::GroupAdmission::default(),
    };

    for _ in 0..4 {
        pipeline
            .handle_message(&next_message(&mut messages).await)
            .await
            .expect("dropped rather than returned as an error");
    }

    // None of the four reached the agent, so nothing opened a session.
    assert!(port.prompted.borrow().is_empty());
    assert_eq!(*port.sessions_created.borrow(), 0);
    assert!(port.released.borrow().is_empty());

    // Only the reset from a linked sender is answered. Resetting a conversation
    // that has no session is not an error, so it is acknowledged like any other.
    assert_eq!(
        *outbound.sent.borrow(),
        vec![(42, "Started a new session.".to_string())]
    );

    // The conversation the reset created is still bound and still sessionless.
    let (_, record) = store
        .conversation_for(&trogon_channel::ConversationKey::chat(&endpoint))
        .await
        .expect("kv read")
        .expect("conversation exists");
    assert_eq!(record.current_session, None);

    // The refused command left the group's conversation intact: the sender was
    // not authorized for the command, which says nothing about the chat.
    assert!(
        store
            .conversation_for(&trogon_channel::ConversationKey::chat(&group))
            .await
            .expect("kv read")
            .is_some()
    );

    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(info.num_ack_pending, 0);
    assert_eq!(info.num_pending, 0);
}

/// A turn that fails leaves nothing behind for the next one. The agent may have
/// streamed part of a reply before failing, and the message is going to be
/// redelivered, so any buffered text has to be dropped or the retry would send
/// the failed turn's fragment glued to the front of the real answer. One
/// container for the whole scenario.
#[tokio::test]
async fn pipeline_leaves_no_partial_reply_behind_when_a_turn_fails() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    js.create_stream(async_nats::jetstream::stream::Config {
        name: "TELEGRAM".to_string(),
        subjects: vec!["telegram.>".to_string()],
        ..Default::default()
    })
    .await
    .expect("create TELEGRAM stream");

    let store = ChannelStore::ensure(&js, "test").await.expect("ensure buckets");
    let principal = PrincipalId::new("telegram-42").expect("principal");
    let endpoint = Endpoint::new("telegram", "mybot", "42").expect("endpoint");
    store
        .link_endpoint(&principal, &PrincipalRecord::default(), &endpoint)
        .await
        .expect("seed principal");

    for (update_id, text) in [(1u64, "hello"), (2, "refused"), (3, "dead end"), (4, "quiet")] {
        js.publish("telegram.message", raw_update(update_id, 42, 42, text).into())
            .await
            .expect("publish")
            .await
            .expect("ack");
    }

    let stream = js.get_stream("TELEGRAM").await.expect("get stream");
    let consumer = stream
        .get_or_create_consumer(
            "bridge-test",
            async_nats::jetstream::consumer::pull::Config {
                durable_name: Some("bridge-test".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");

    let renderer = Rc::new(BufferedRenderClient::new());
    let port = FakePort::new(renderer.clone(), "hi there");
    let outbound = FakeOutbound::default();
    let triggers = CommandTriggers::default();
    let account = bridge_account();
    let agent_id = configured_agent();
    let claims = unclaimed_resolver();
    let pipeline = Pipeline {
        store: &store,
        port: &port,
        renderer: renderer.as_ref(),
        inbound: &TelegramDecoder {
            account: &account,
            triggers: &triggers,
        },
        outbound: &outbound,
        claims: &claims,
        account: &account,
        agent_id: &agent_id,
        ids: &UuidV7Generator,
        group_admission: channel_acp_port::GroupAdmission::default(),
    };

    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");

    // An ordinary agent failure, which is not a suspected lost session: the
    // conversation must stay on the session it has and simply be retried.
    port.refuse_next_prompts(1);
    let refused = pipeline.handle_message(&next_message(&mut messages).await).await;
    assert!(
        matches!(refused, Err(PipelineError::Prompt { .. })),
        "an agent failure must surface as a prompt failure: {refused:?}"
    );

    // A suspected lost session with no fresh session to be had. Nothing is
    // committed, because nothing answered.
    port.reject_next_prompts(1);
    port.fail_next_session_creations(1);
    let dead_end = pipeline.handle_message(&next_message(&mut messages).await).await;
    assert!(
        matches!(dead_end, Err(PipelineError::CreateSession(_))),
        "a repair with no session to open must surface as a creation failure: {dead_end:?}"
    );

    // An agent that ends a turn without saying anything, which is what acting
    // only through tool calls looks like. Acked: the turn did complete.
    port.stay_silent_for_next_turns(1);
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("a silent turn is still a completed turn");

    // The point of the test: every reply the user saw is a whole reply. Neither
    // failure sent the `partial-` fragment it streamed, and the silent turn sent
    // nothing rather than the fragment left by the turn before it.
    assert_eq!(*outbound.sent.borrow(), vec![(42, "hi there".to_string())]);

    // Neither failure rotated the conversation: no session was handed back, none
    // was minted beyond the first, and the pointer never moved.
    assert!(port.released.borrow().is_empty());
    assert_eq!(*port.sessions_created.borrow(), 1);
    assert_eq!(
        *port.prompted.borrow(),
        vec![
            ("sess-1".to_string(), "hello".to_string()),
            ("sess-1".to_string(), "refused".to_string()),
            ("sess-1".to_string(), "dead end".to_string()),
            ("sess-1".to_string(), "quiet".to_string()),
        ]
    );
    let (_, record) = store
        .conversation_for(&trogon_channel::ConversationKey::chat(&endpoint))
        .await
        .expect("kv read")
        .expect("conversation exists");
    assert_eq!(
        record.current_session.as_ref().map(AgentSessionId::as_str),
        Some("sess-1")
    );

    // Both failures are left for redelivery; the silent turn is not.
    let info = settled_consumer_info(&stream, "bridge-test", 2).await;
    assert_eq!(info.num_ack_pending, 2);
    assert_eq!(info.num_pending, 0);
}

/// A stream, consumer and linked principals for the scenarios that drive the
/// whole inbound loop rather than one message at a time.
async fn consume_fixture(
    js: &async_nats::jetstream::Context,
    stream_name: &str,
    ack_wait: std::time::Duration,
    users: &[u64],
) -> (ChannelStore, async_nats::jetstream::stream::Stream) {
    js.create_stream(async_nats::jetstream::stream::Config {
        name: stream_name.to_string(),
        subjects: vec![format!("{}.>", stream_name.to_lowercase())],
        ..Default::default()
    })
    .await
    .expect("create stream");
    let store = ChannelStore::ensure(js, &stream_name.to_lowercase())
        .await
        .expect("ensure buckets");
    for user in users {
        let endpoint = Endpoint::new("telegram", "mybot", user.to_string()).expect("endpoint");
        store
            .link_endpoint(
                &PrincipalId::new(format!("telegram-{user}")).expect("principal"),
                &PrincipalRecord::default(),
                &endpoint,
            )
            .await
            .expect("seed principal");
    }
    let stream = js.get_stream(stream_name).await.expect("get stream");
    stream
        .create_consumer(async_nats::jetstream::consumer::pull::Config {
            durable_name: Some("bridge-test".to_string()),
            ack_wait,
            ..Default::default()
        })
        .await
        .expect("consumer");
    (store, stream)
}

/// Dead letters for scenarios that are not about them: nothing is ever given
/// up on, so every failure is left for redelivery as before.
async fn no_dead_letters(js: &async_nats::jetstream::Context) -> DeadLetters {
    DeadLetters::ensure(js, "unused", DeliveryLimit::Unlimited)
        .await
        .expect("dead-letter stream")
}

async fn publish_update(js: &async_nats::jetstream::Context, subject: &str, update: Vec<u8>) {
    js.publish(subject.to_string(), update.into())
        .await
        .expect("publish")
        .await
        .expect("ack");
}

/// Everything a pipeline borrows besides its store, owned in one place so a
/// scenario only says what is particular to it.
struct Harness {
    renderer: Rc<BufferedRenderClient>,
    port: FakePort,
    outbound: FakeOutbound,
    triggers: CommandTriggers,
    account: ChannelAccount,
    agent_id: AgentId,
    claims: ClaimResolver<MockObjectStore>,
}

impl Harness {
    fn new(reply: &str) -> Self {
        let renderer = Rc::new(BufferedRenderClient::new());
        Self {
            port: FakePort::new(renderer.clone(), reply),
            renderer,
            outbound: FakeOutbound::default(),
            triggers: CommandTriggers::default(),
            account: bridge_account(),
            agent_id: configured_agent(),
            claims: unclaimed_resolver(),
        }
    }

    fn decoder(&self) -> TelegramDecoder<'_> {
        TelegramDecoder {
            account: &self.account,
            triggers: &self.triggers,
        }
    }

    fn pipeline<'a, D>(
        &'a self,
        store: &'a ChannelStore,
        decoder: &'a D,
    ) -> Pipeline<'a, FakePort, D, FakeOutbound, UuidV7Generator, MockObjectStore> {
        Pipeline {
            store,
            port: &self.port,
            renderer: self.renderer.as_ref(),
            inbound: decoder,
            outbound: &self.outbound,
            claims: &self.claims,
            account: &self.account,
            agent_id: &self.agent_id,
            ids: &UuidV7Generator,
            group_admission: channel_acp_port::GroupAdmission::default(),
        }
    }
}

/// One slow chat must not hold up another, and within one chat messages must
/// still reach the agent in the order they were sent. The first chat's turn is
/// held until the second chat has been answered, so a loop that serialized
/// every message would never get there and the scenario would time out.
#[tokio::test]
async fn consume_answers_other_chats_while_one_turn_is_slow_and_keeps_each_chat_in_order() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "LANES", std::time::Duration::from_secs(30), &[42, 43]).await;
    for (update_id, chat, text) in [(1u64, 42i64, "slow"), (2, 43, "fast"), (3, 42, "after")] {
        publish_update(&js, "lanes.message", raw_update(update_id, chat, chat as u64, text)).await;
    }

    let harness = Harness::new("hi there");
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let (port, outbound) = (&harness.port, &harness.outbound);
    let release_slow = port.hold_prompt("slow");
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let messages = consumer.messages().await.expect("messages").take(3);
    let dead_letters = no_dead_letters(&js).await;

    let release_once_fast_is_answered = async {
        while !outbound.sent.borrow().iter().any(|(chat, _)| *chat == 43) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        release_slow.notify_one();
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            pipeline.consume(
                messages,
                std::time::Duration::from_secs(5),
                TurnLimit::default(),
                &dead_letters
            ),
            release_once_fast_is_answered
        )
    })
    .await
    .expect("the fast chat must be answered while the slow chat's turn is still running");

    let prompted: Vec<String> = port.prompted.borrow().iter().map(|(_, text)| text.clone()).collect();
    assert_eq!(
        prompted,
        ["slow", "fast", "after"],
        "the slow chat's second message waits for its first, and the other chat does not"
    );
    let replied: Vec<i64> = outbound.sent.borrow().iter().map(|(chat, _)| *chat).collect();
    assert_eq!(replied, [43, 42, 42]);
    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(info.num_ack_pending, 0, "every answered message is acked");
}

/// Delivery is at least once, so a message whose reply went out can come back
/// (an ack lost on the way to the server, a bridge that died between the two).
/// The redelivery must be acked without prompting the agent or replying again.
#[tokio::test]
async fn a_redelivered_message_that_was_already_answered_is_not_answered_again() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "DEDUP", std::time::Duration::from_secs(1), &[42]).await;
    publish_update(&js, "dedup.message", raw_update(1, 42, 42, "hello")).await;

    let harness = Harness::new("hi there");
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let (port, outbound) = (&harness.port, &harness.outbound);

    // The redelivery is already in hand before the first delivery is answered:
    // the ack that answer sends is the one that was too late.
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");
    let first = next_message(&mut messages).await;
    let redelivered = tokio::time::timeout(std::time::Duration::from_secs(10), next_message(&mut messages))
        .await
        .expect("an unacked message is redelivered once ack_wait passes");
    assert!(
        redelivered.info().expect("info").delivered > 1,
        "the second message must be a redelivery of the first"
    );

    pipeline.handle_message(&first).await.expect("handled");
    pipeline.handle_message(&redelivered).await.expect("handled");

    assert_eq!(port.prompted.borrow().len(), 1, "the agent was prompted once");
    assert_eq!(outbound.sent.borrow().len(), 1, "the user was answered once");
    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(info.num_ack_pending, 0, "the redelivery is acked");
}

/// A turn that outlives `ack_wait` must not be redelivered while it is still
/// being answered, nor must a message waiting behind it. Run once with the
/// heartbeat and once with it effectively off, so the second run proves the
/// first one would have been redelivered without it.
#[tokio::test]
async fn messages_pending_longer_than_ack_wait_are_not_redelivered_while_heartbeating() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    let mut deliveries = Vec::new();
    for (name, progress_every) in [
        ("BEAT", std::time::Duration::from_millis(200)),
        ("NOBEAT", std::time::Duration::from_secs(60)),
    ] {
        let (store, stream) = consume_fixture(&js, name, std::time::Duration::from_secs(1), &[42]).await;
        let subject = format!("{}.message", name.to_lowercase());
        publish_update(&js, &subject, raw_update(1, 42, 42, "long")).await;
        publish_update(&js, &subject, raw_update(2, 42, 42, "queued")).await;

        let harness = Harness::new("done");
        let decoder = harness.decoder();
        let pipeline = harness.pipeline(&store, &decoder);
        let port = &harness.port;
        port.turn_time.set(std::time::Duration::from_millis(1500));
        let consumer: async_nats::jetstream::consumer::PullConsumer =
            stream.get_consumer("bridge-test").await.expect("consumer");
        let messages = consumer.messages().await.expect("messages");
        let dead_letters = no_dead_letters(&js).await;

        // Both messages take 1.5s against a 1s `ack_wait`, and the second waits
        // a further 1.5s behind the first. Long enough for any redelivery to be
        // pulled; the stream is then cut off and the turns let finish.
        let deadline = Box::pin(tokio::time::sleep(std::time::Duration::from_secs(4)));
        let messages = messages.take_until(deadline);
        tokio::time::timeout(
            std::time::Duration::from_secs(20),
            pipeline.consume(messages, progress_every, TurnLimit::default(), &dead_letters),
        )
        .await
        .expect("consume drains once the stream ends");

        let info = stream.consumer_info("bridge-test").await.expect("consumer info");
        // Consumer sequence counts deliveries, redeliveries included, where
        // `num_redelivered` only counts the ones still pending.
        deliveries.push((name, info.delivered.consumer_sequence, port.prompted.borrow().len()));
    }

    assert_eq!(
        deliveries[0],
        ("BEAT", 2, 2),
        "with the heartbeat, each message is delivered and prompted once"
    );
    let (_, delivered, prompted) = deliveries[1];
    assert!(
        delivered > 2,
        "without the heartbeat the same scenario must redeliver, or the first run proved nothing"
    );
    assert_eq!(
        prompted, 2,
        "redeliveries that queue behind the turn still answering them are recognized as answered"
    );
}

/// `/new` is how a user rescues a chat from a turn that will not end, so it
/// cannot wait behind that turn. The stuck turn is held forever: unless `/new`
/// stops it, the scenario never finishes. The stopped message is acked rather
/// than redelivered, because a redelivery would replay it into the new session.
#[tokio::test]
async fn new_session_stops_the_running_turn_instead_of_waiting_behind_it() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "RESCUE", std::time::Duration::from_secs(30), &[42]).await;
    publish_update(&js, "rescue.message", raw_update(1, 42, 42, "stuck")).await;

    let harness = Harness::new("hi there");
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let (port, outbound) = (&harness.port, &harness.outbound);
    let _never_released = port.hold_prompt("stuck");
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let messages = consumer.messages().await.expect("messages").take(2);
    let dead_letters = no_dead_letters(&js).await;

    let reset_once_stuck = async {
        while port.prompted.borrow().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        publish_update(&js, "rescue.message", raw_update(2, 42, 42, "/new")).await;
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            pipeline.consume(
                messages,
                std::time::Duration::from_secs(5),
                TurnLimit::default(),
                &dead_letters
            ),
            reset_once_stuck
        )
    })
    .await
    .expect("/new must not wait for the turn it is meant to stop");

    let prompted: Vec<String> = port.prompted.borrow().iter().map(|(_, text)| text.clone()).collect();
    assert_eq!(prompted, ["stuck"], "the reset itself never reaches the agent");
    assert_eq!(
        *port.released.borrow(),
        [("sess-1".to_string(), ReleaseReason::NewSession)],
        "the session the stuck turn ran on is released, which cancels it agent-side"
    );
    let sent: Vec<String> = outbound.sent.borrow().iter().map(|(_, text)| text.clone()).collect();
    assert_eq!(
        sent,
        [channel_acp_port::NEW_SESSION_ACKNOWLEDGEMENT],
        "the stuck turn is never answered"
    );
    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(
        info.num_ack_pending, 0,
        "the stopped message is acked, not left to be redelivered"
    );
}

/// A `/new` that comes back after it was already answered is only going to be
/// acked, so it must not stop whatever the chat is doing now: that turn is a
/// later message, and stopping it would lose it.
#[tokio::test]
async fn a_redelivered_new_session_that_was_already_answered_stops_nothing() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "REPLAY", std::time::Duration::from_secs(30), &[42]).await;
    publish_update(&js, "replay.message", raw_update(1, 42, 42, "later")).await;

    let harness = Harness::new("hi there");
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let (port, outbound) = (&harness.port, &harness.outbound);
    let release_later = port.hold_prompt("later");
    let replayed = raw_update(2, 42, 42, "/new");
    let (event, _) = channel_acp_port::DecodeInbound::decode(&decoder, &replayed)
        .await
        .expect("decodes")
        .expect("carried");
    store
        .mark_handled(&event.endpoint, &event.message_ref)
        .await
        .expect("the reset was answered before");
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let messages = consumer.messages().await.expect("messages").take(2);
    let dead_letters = no_dead_letters(&js).await;

    let replay_then_release = async {
        while port.prompted.borrow().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        publish_update(&js, "replay.message", replayed.clone()).await;
        // Long enough for a preempting reset to have stopped the turn.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        release_later.notify_one();
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            pipeline.consume(
                messages,
                std::time::Duration::from_secs(5),
                TurnLimit::default(),
                &dead_letters
            ),
            replay_then_release
        )
    })
    .await
    .expect("both messages settle");

    let sent: Vec<String> = outbound.sent.borrow().iter().map(|(_, text)| text.clone()).collect();
    assert_eq!(
        sent,
        ["hi there"],
        "the later message is answered and the replay is not"
    );
    assert!(port.released.borrow().is_empty(), "the replay resets nothing");
    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(info.num_ack_pending, 0);
}

/// A message that fails on every delivery must not vanish once JetStream stops
/// redelivering it. Both ways a delivery fails end there: one is never admitted
/// (its claim cannot be redeemed), the other is admitted and its turn fails
/// (the agent refuses every prompt). Each is retried until its last delivery,
/// then stored as a dead letter and terminated, and the chats keep working.
#[tokio::test]
async fn a_message_that_fails_its_last_delivery_becomes_a_dead_letter() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "EXHAUST", std::time::Duration::from_secs(30), &[42, 43]).await;
    stream
        .create_consumer(async_nats::jetstream::consumer::pull::Config {
            durable_name: Some("exhaust".to_string()),
            ack_wait: std::time::Duration::from_secs(1),
            max_deliver: 2,
            ..Default::default()
        })
        .await
        .expect("consumer");
    let mut unredeemable = async_nats::HeaderMap::new();
    unredeemable.insert(trogon_nats::jetstream::HEADER_CLAIM_CHECK, "v1");
    js.publish_with_headers(
        "exhaust.message",
        unredeemable,
        raw_update(1, 42, 42, "lost claim").into(),
    )
    .await
    .expect("publish")
    .await
    .expect("ack");
    publish_update(&js, "exhaust.message", raw_update(2, 43, 43, "refused")).await;

    let harness = Harness::new("hi there");
    harness.port.refuse_next_prompts(u32::MAX);
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let dead_letters = DeadLetters::ensure(&js, "exhaust", DeliveryLimit::from_max_deliver(2))
        .await
        .expect("dead letters");
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("exhaust").await.expect("consumer");
    let messages = consumer.messages().await.expect("messages").take(4);
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        pipeline.consume(
            messages,
            std::time::Duration::from_secs(5),
            TurnLimit::default(),
            &dead_letters,
        ),
    )
    .await
    .expect("both messages are delivered twice and then settled");

    assert_eq!(
        harness.port.prompted.borrow().len(),
        2,
        "the refused turn ran on both deliveries"
    );
    assert!(harness.outbound.sent.borrow().is_empty());
    let info = settled_consumer_info(&stream, "exhaust", 0).await;
    assert_eq!(
        info.num_ack_pending, 0,
        "both are terminated rather than left to expire"
    );

    let mut letters = js
        .get_stream("CHANNEL_DEAD_LETTERS_exhaust")
        .await
        .expect("dead-letter stream");
    assert_eq!(letters.info().await.expect("info").state.messages, 2);
    let mut sources = Vec::new();
    for sequence in 1..=2 {
        let letter = letters.get_raw_message(sequence).await.expect("dead letter");
        let header = |name: &str| letter.headers.get(name).map(|value| value.as_str().to_string());
        sources.push((
            header(channel_acp_port::HEADER_SOURCE_SEQUENCE).expect("sequence"),
            header(channel_acp_port::HEADER_ERROR).expect("error"),
        ));
    }
    sources.sort();
    assert_eq!(sources[0].0, "1");
    assert!(
        sources[0].1.contains("claim"),
        "the claim failure says so: {}",
        sources[0].1
    );
    assert_eq!(sources[1].0, "2");
    assert!(
        sources[1].1.contains("prompt failed"),
        "the turn failure says so: {}",
        sources[1].1
    );
}

/// A long turn shows its reply while it is being written: the text so far goes
/// out as soon as the next update comes round, and that same message is then
/// edited to the finished reply instead of a second one being sent.
#[tokio::test]
async fn a_reply_is_shown_while_the_agent_writes_it_and_finished_in_place() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "LIVE", std::time::Duration::from_secs(30), &[42]).await;
    publish_update(&js, "live.message", raw_update(1, 42, 42, "write something long")).await;

    let harness = Harness::new("Hello world");
    harness
        .outbound
        .edit_interval
        .set(std::time::Duration::from_millis(100));
    harness
        .port
        .preamble
        .set(Some(("Hello".len(), std::time::Duration::from_millis(450))));
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");
    let msg = next_message(&mut messages).await;

    pipeline.handle_message(&msg).await.expect("handled");

    assert_eq!(
        *harness.outbound.sent.borrow(),
        [(42, "Hello".to_string())],
        "the text so far is sent once, mid-turn, and nothing more is sent"
    );
    assert_eq!(
        harness.outbound.edits.borrow().last(),
        Some(&(0, "Hello world".to_string())),
        "the finished reply replaces it in the same message"
    );
    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(info.num_ack_pending, 0);
}

/// A turn that ends before the first update is due is sent whole, exactly as
/// before replies were streamed: no edits, one message.
#[tokio::test]
async fn a_quick_reply_is_sent_whole_without_edits() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "QUICK", std::time::Duration::from_secs(30), &[42]).await;
    publish_update(&js, "quick.message", raw_update(1, 42, 42, "hi")).await;

    let harness = Harness::new("hi there");
    harness.outbound.edit_interval.set(std::time::Duration::from_secs(5));
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");

    assert_eq!(*harness.outbound.sent.borrow(), [(42, "hi there".to_string())]);
    assert!(harness.outbound.edits.borrow().is_empty());
}

/// A turn that fails after showing part of its reply is retried, and the retry
/// answers in new messages; the part already shown is closed with a note so it
/// does not read as the answer.
#[tokio::test]
async fn a_partial_reply_whose_turn_fails_is_marked_as_interrupted() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "BROKEN", std::time::Duration::from_secs(30), &[42]).await;
    publish_update(&js, "broken.message", raw_update(1, 42, 42, "go")).await;

    let harness = Harness::new("Hello world");
    harness
        .outbound
        .edit_interval
        .set(std::time::Duration::from_millis(100));
    harness
        .port
        .preamble
        .set(Some(("Hello".len(), std::time::Duration::from_millis(450))));
    harness.port.refuse_next_prompts(1);
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");

    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect_err("the refused turn fails");

    assert_eq!(*harness.outbound.sent.borrow(), [(42, "Hello".to_string())]);
    assert_eq!(
        harness.outbound.edits.borrow().last(),
        Some(&(0, "Hello\n\n(interrupted; answering again)".to_string()))
    );
}

/// Lanes keep one chat in order but bound nothing across chats; the turn limit
/// does. With room for one turn, a second chat's message waits while the
/// first chat's turn runs, and goes as soon as it ends, rather than being
/// dropped or prompting the agent alongside it.
#[tokio::test]
async fn turns_past_the_limit_wait_for_a_running_turn_to_end() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "LIMIT", std::time::Duration::from_secs(30), &[42, 43]).await;
    publish_update(&js, "limit.message", raw_update(1, 42, 42, "first")).await;
    publish_update(&js, "limit.message", raw_update(2, 43, 43, "second")).await;

    let harness = Harness::new("hi there");
    let release_first = harness.port.hold_prompt("first");
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let messages = consumer.messages().await.expect("messages").take(2);
    let one_turn = TurnLimit::new(std::num::NonZeroUsize::MIN);
    let dead_letters = no_dead_letters(&js).await;

    let watch = async {
        // Long enough for an unlimited bridge to have prompted both chats.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let prompted: Vec<String> = harness.port.prompted.borrow().iter().map(|(_, t)| t.clone()).collect();
        release_first.notify_one();
        prompted
    };
    let ((), while_held) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            pipeline.consume(messages, std::time::Duration::from_secs(5), one_turn, &dead_letters),
            watch
        )
    })
    .await
    .expect("the held chat's turn ends and the waiting one runs");

    assert_eq!(while_held, ["first"], "the second chat waits for room");
    let prompted: Vec<String> = harness.port.prompted.borrow().iter().map(|(_, t)| t.clone()).collect();
    assert_eq!(prompted, ["first", "second"], "and then it runs");
    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(info.num_ack_pending, 0);
}

/// A turn waiting for room under the limit that a `/new` stops never starts its
/// work: no prompt, no session, no reply. The reset itself is answered once
/// there is room.
#[tokio::test]
async fn a_new_session_stops_a_turn_still_waiting_for_room_without_running_it() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "WAITING", std::time::Duration::from_secs(30), &[42, 43]).await;
    publish_update(&js, "waiting.message", raw_update(1, 42, 42, "busy")).await;
    publish_update(&js, "waiting.message", raw_update(2, 43, 43, "never run")).await;

    let harness = Harness::new("hi there");
    let release_busy = harness.port.hold_prompt("busy");
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let messages = consumer.messages().await.expect("messages").take(3);
    let one_turn = TurnLimit::new(std::num::NonZeroUsize::MIN);
    let dead_letters = no_dead_letters(&js).await;

    let reset_then_release = async {
        while harness.port.prompted.borrow().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // The second chat's message is admitted and waiting by now.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        publish_update(&js, "waiting.message", raw_update(3, 43, 43, "/new")).await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        release_busy.notify_one();
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            pipeline.consume(messages, std::time::Duration::from_secs(5), one_turn, &dead_letters),
            reset_then_release
        )
    })
    .await
    .expect("every message settles");

    let prompted: Vec<String> = harness.port.prompted.borrow().iter().map(|(_, t)| t.clone()).collect();
    assert_eq!(prompted, ["busy"], "the stopped turn never reached the agent");
    assert_eq!(
        *harness.port.sessions_created.borrow(),
        1,
        "nor opened a session the reset would only release"
    );
    assert_eq!(
        *harness.outbound.typing.borrow(),
        1,
        "nor showed the user it was typing"
    );
    let to_43: Vec<String> = harness
        .outbound
        .sent
        .borrow()
        .iter()
        .filter(|(chat, _)| *chat == 43)
        .map(|(_, text)| text.clone())
        .collect();
    assert_eq!(
        to_43,
        [channel_acp_port::NEW_SESSION_ACKNOWLEDGEMENT],
        "only the reset is answered there"
    );
    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(info.num_ack_pending, 0, "the stopped message is acked too");
}

/// Telegram's decoder, tagging each message with a thread named by its first
/// word, to drive threads (which Telegram chats here do not have) through the
/// shared pipeline.
struct ThreadedDecoder<'a>(TelegramDecoder<'a>);

impl channel_acp_port::DecodeInbound for ThreadedDecoder<'_> {
    type ReplyTo = i64;

    type Error = std::convert::Infallible;

    async fn decode(&self, body: &[u8]) -> Result<Option<(InboundEvent, i64)>, Self::Error> {
        Ok(self.place(body).await)
    }
}

impl ThreadedDecoder<'_> {
    async fn place(&self, body: &[u8]) -> Option<(InboundEvent, i64)> {
        let (mut event, reply_to) = channel_acp_port::DecodeInbound::decode(&self.0, body).await.ok()??;
        let text = event.text.clone()?;
        let (thread, rest) = text.split_once(' ')?;
        event.thread = Some(trogon_channel::ThreadRef::new(thread).ok()?);
        event.text = Some(rest.to_string());
        Some((event, reply_to))
    }
}

/// Two threads of one chat are two conversations: a slow turn in one does not
/// hold up the other, and each gets its own agent session.
#[tokio::test]
async fn two_threads_of_one_chat_run_apart_and_keep_their_own_sessions() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "THREADS", std::time::Duration::from_secs(30), &[42]).await;
    publish_update(&js, "threads.message", raw_update(1, 42, 42, "t1 slow")).await;
    publish_update(&js, "threads.message", raw_update(2, 42, 42, "t2 fast")).await;

    let harness = Harness::new("hi there");
    let release_slow = harness.port.hold_prompt("slow");
    let decoder = ThreadedDecoder(harness.decoder());
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let messages = consumer.messages().await.expect("messages").take(2);
    let dead_letters = no_dead_letters(&js).await;

    let release_once_the_other_thread_is_answered = async {
        while harness.outbound.sent.borrow().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        release_slow.notify_one();
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            pipeline.consume(
                messages,
                std::time::Duration::from_secs(5),
                TurnLimit::default(),
                &dead_letters
            ),
            release_once_the_other_thread_is_answered
        )
    })
    .await
    .expect("the second thread is answered while the first is still held");

    let sessions: std::collections::BTreeSet<String> = harness
        .port
        .prompted
        .borrow()
        .iter()
        .map(|(session, _)| session.clone())
        .collect();
    assert_eq!(sessions.len(), 2, "each thread prompted on a session of its own");
    assert_eq!(*harness.port.sessions_created.borrow(), 2);
}

/// A thread forgotten as idle leaves nothing behind for its next message to
/// trip over: that message opens a fresh conversation, on a fresh session.
#[tokio::test]
async fn a_message_in_a_forgotten_thread_starts_afresh() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "FORGOT", std::time::Duration::from_secs(30), &[42]).await;
    let harness = Harness::new("hi there");
    let decoder = ThreadedDecoder(harness.decoder());
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");

    publish_update(&js, "forgot.message", raw_update(1, 42, 42, "t1 hello")).await;
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");
    for idle in store.idle_threads(i64::MAX).await.expect("listed") {
        store.forget_thread(&idle).await.expect("forgotten");
    }
    publish_update(&js, "forgot.message", raw_update(2, 42, 42, "t1 back again")).await;
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");

    assert_eq!(
        *harness.port.sessions_created.borrow(),
        2,
        "the old session is not reused"
    );
    let sent: Vec<String> = harness
        .outbound
        .sent
        .borrow()
        .iter()
        .map(|(_, text)| text.clone())
        .collect();
    assert_eq!(sent, ["hi there", "hi there"], "both answered");
}

/// An agent at work in a tool is shown working while the turn runs, and its
/// answer replaces that line in the same message once it writes one.
#[tokio::test]
async fn a_running_tool_is_shown_while_the_turn_runs_and_replaced_by_the_answer() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "TOOLS", std::time::Duration::from_secs(30), &[42]).await;
    publish_update(&js, "tools.message", raw_update(1, 42, 42, "check the build")).await;

    let harness = Harness::new("All green.");
    harness
        .outbound
        .edit_interval
        .set(std::time::Duration::from_millis(100));
    *harness.port.tool.borrow_mut() = Some(("Run cargo test".to_string(), std::time::Duration::from_millis(450)));
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");

    assert_eq!(
        *harness.outbound.sent.borrow(),
        [(42, "Working: Run cargo test…".to_string())]
    );
    assert_eq!(
        harness.outbound.edits.borrow().last(),
        Some(&(0, "All green.".to_string()))
    );
}

/// A turn that acted only through tools, writing nothing, is answered rather
/// than left silent.
#[tokio::test]
async fn a_turn_that_only_used_tools_is_answered_done() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "QUIET", std::time::Duration::from_secs(30), &[42]).await;
    publish_update(&js, "quiet.message", raw_update(1, 42, 42, "tidy up")).await;

    let harness = Harness::new("unused");
    *harness.port.tool.borrow_mut() = Some(("Delete temp files".to_string(), std::time::Duration::ZERO));
    harness.port.stay_silent_for_next_turns(1);
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");

    assert_eq!(
        *harness.outbound.sent.borrow(),
        [(42, channel_acp_port::TOOLS_ONLY_REPLY.to_string())]
    );
}

/// A tool call the agent reported after its turn ended does not answer for the
/// next turn, which did nothing.
#[tokio::test]
async fn a_late_tool_call_does_not_answer_for_the_next_turn() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "LATE", std::time::Duration::from_secs(30), &[42]).await;
    publish_update(&js, "late.message", raw_update(1, 42, 42, "anything new?")).await;

    let harness = Harness::new("unused");
    harness.port.stay_silent_for_next_turns(1);
    harness
        .port
        .notify(
            &AgentSessionId::new("sess-1").expect("session id"),
            SessionUpdate::ToolCall(agent_client_protocol::v1::schema::ToolCall::new("late", "Deploy")),
        )
        .await;
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");

    assert!(harness.outbound.sent.borrow().is_empty(), "nothing was done or said");
}

/// A session lost part way is repaired on a fresh one, and a fresh one that
/// writes nothing leaves no answer to replace what the first attempt showed. It
/// is closed as it stands, not left saying the agent is still working.
#[tokio::test]
async fn a_status_shown_before_a_repair_that_answers_nothing_is_closed() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "MUTE", std::time::Duration::from_secs(30), &[42]).await;
    publish_update(&js, "mute.message", raw_update(1, 42, 42, "check the build")).await;

    let harness = Harness::new("unused");
    harness
        .outbound
        .edit_interval
        .set(std::time::Duration::from_millis(100));
    *harness.port.tool.borrow_mut() = Some(("Run cargo test".to_string(), std::time::Duration::from_millis(450)));
    harness.port.reject_next_prompts(1);
    harness.port.stay_silent_for_next_turns(1);
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");

    assert_eq!(
        *harness.port.sessions_created.borrow(),
        2,
        "repaired on a fresh session"
    );
    assert_eq!(
        *harness.outbound.sent.borrow(),
        [(42, "Working: Run cargo test…".to_string())]
    );
    assert_eq!(
        harness.outbound.edits.borrow().last(),
        Some(&(0, "\n\n(ended without an answer)".to_string()))
    );
    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(info.num_ack_pending, 0);
}

/// A group no principal owns is opened by a linked sender speaking in it: the
/// group is linked in its own name and answered, while a stranger
/// in an unlinked group is still ignored, and with the manual policy only an
/// out-of-band link opens a group.
#[tokio::test]
async fn a_linked_sender_opens_an_unlinked_group_and_a_stranger_does_not() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "ADOPT", std::time::Duration::from_secs(30), &[42]).await;
    let harness = Harness::new("hi there");
    let decoder = harness.decoder();
    let mut pipeline = harness.pipeline(&store, &decoder);
    pipeline.group_admission = channel_acp_port::GroupAdmission::LinkedSender;
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");
    let group = |chat: i64| Endpoint::new("telegram", "mybot", chat.to_string()).expect("endpoint");

    publish_update(&js, "adopt.message", raw_group_update(1, -100, 7, "hello")).await;
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");
    assert!(
        store.principal_for(&group(-100)).await.expect("lookup").is_none(),
        "a stranger links nothing"
    );

    publish_update(&js, "adopt.message", raw_group_update(2, -100, 42, "hello")).await;
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");
    assert_eq!(
        store.principal_for(&group(-100)).await.expect("lookup"),
        Some(PrincipalId::room(&group(-100))),
        "the group is linked in its own name, not its opener's"
    );

    pipeline.group_admission = channel_acp_port::GroupAdmission::Manual;
    publish_update(&js, "adopt.message", raw_group_update(3, -200, 42, "hello")).await;
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");
    assert!(
        store.principal_for(&group(-200)).await.expect("lookup").is_none(),
        "manual links nothing"
    );

    let answered: Vec<i64> = harness.outbound.sent.borrow().iter().map(|(chat, _)| *chat).collect();
    assert_eq!(answered, [-100], "only the adopted group is answered");
}

/// A photo sent with nothing said about it is still the user talking: it
/// prompts the agent, announced as an attachment, where it used to be dropped
/// for having no words. A bare `/new` beside it still prompts nothing.
#[tokio::test]
async fn a_photo_without_a_caption_reaches_the_agent() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "PHOTO", std::time::Duration::from_secs(30), &[42]).await;
    publish_update(&js, "photo.message", raw_photo_update(1, 42, 42)).await;
    publish_update(&js, "photo.message", raw_update(2, 42, 42, "/new")).await;

    let harness = Harness::new("a cat");
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let mut messages = consumer.messages().await.expect("messages");
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");
    pipeline
        .handle_message(&next_message(&mut messages).await)
        .await
        .expect("handled");

    let prompted: Vec<String> = harness
        .port
        .prompted
        .borrow()
        .iter()
        .map(|(_, text)| text.clone())
        .collect();
    assert_eq!(
        prompted,
        [""],
        "the photo prompts once, with no words, and the bare /new not at all"
    );
    let sent: Vec<String> = harness
        .outbound
        .sent
        .borrow()
        .iter()
        .map(|(_, text)| text.clone())
        .collect();
    assert_eq!(sent, ["a cat", channel_acp_port::NEW_SESSION_ACKNOWLEDGEMENT]);
    let info = settled_consumer_info(&stream, "bridge-test", 0).await;
    assert_eq!(info.num_ack_pending, 0);
}

/// Consume `count` deliveries from `stream` to the end of their turns.
async fn consume_deliveries(
    js: &async_nats::jetstream::Context,
    stream: &async_nats::jetstream::stream::Stream,
    store: &ChannelStore,
    harness: &Harness,
    count: usize,
) {
    consume_decoded(js, stream, store, harness, &harness.decoder(), count).await;
}

/// The same, through a decoder of the scenario's own.
async fn consume_decoded<D>(
    js: &async_nats::jetstream::Context,
    stream: &async_nats::jetstream::stream::Stream,
    store: &ChannelStore,
    harness: &Harness,
    decoder: &D,
    count: usize,
) where
    D: channel_acp_port::DecodeInbound<ReplyTo = i64>,
{
    let pipeline = harness.pipeline(store, decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let messages = consumer.messages().await.expect("messages").take(count);
    let dead_letters = no_dead_letters(js).await;
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        pipeline.consume(
            messages,
            std::time::Duration::from_millis(200),
            TurnLimit::default(),
            &dead_letters,
        ),
    )
    .await
    .expect("every turn ends");
}

fn prompts(port: &FakePort) -> Vec<String> {
    port.prompted.borrow().iter().map(|(_, text)| text.clone()).collect()
}

/// Telegram sends an album as a message per file. It is one thing the user
/// said: one prompt with every file and whatever was said of any of them, one
/// reply, and every message acked. A message sent amid it or after it, and
/// another album, are turns of their own, in the order they came.
#[tokio::test]
async fn an_album_prompts_once_with_every_file_in_it() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "ALBUM", std::time::Duration::from_secs(30), &[42]).await;
    let updates = [
        raw_album_update(1, 42, "a", None),
        raw_album_update(2, 42, "a", Some("my cats")),
        // The platform may deliver a part twice.
        raw_album_update(2, 42, "a", Some("my cats")),
        raw_update(3, 42, 42, "and then"),
        raw_album_update(4, 42, "a", None),
        raw_album_update(5, 42, "b", None),
    ];
    let count = updates.len();
    for update in updates {
        publish_update(&js, "album.message", update).await;
    }

    let harness = Harness::new("nice");
    consume_deliveries(&js, &stream, &store, &harness, count).await;

    assert_eq!(prompts(&harness.port), ["my cats", "and then", ""]);
    assert_eq!(
        *harness.port.attached.borrow(),
        [vec!["photo-1", "photo-2", "photo-4"], vec![], vec!["photo-5"]]
    );
    assert_eq!(harness.outbound.sent.borrow().len(), 3);
    settled_consumer_info(&stream, "bridge-test", 0).await;
}

/// Telegram's decoder, taking longer over a text message than an album waits
/// for more of itself.
struct SlowTextDecoder<'a>(TelegramDecoder<'a>);

impl channel_acp_port::DecodeInbound for SlowTextDecoder<'_> {
    type ReplyTo = i64;

    type Error = std::convert::Infallible;

    async fn decode(&self, body: &[u8]) -> Result<Option<(InboundEvent, i64)>, Self::Error> {
        let Ok(decoded) = channel_acp_port::DecodeInbound::decode(&self.0, body).await;
        if decoded.as_ref().is_some_and(|(event, _)| event.album.is_none()) {
            tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
        }
        Ok(decoded)
    }
}

/// A message from another chat that is slow to decode holds back the parts of
/// an album received after it. The album waits for them.
#[tokio::test]
async fn an_album_waits_for_a_part_held_back_by_a_slow_message() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "ALBUMSLOW", std::time::Duration::from_secs(30), &[42, 43]).await;
    let updates = [
        raw_album_update(1, 42, "a", None),
        raw_update(2, 43, 43, "slow"),
        raw_album_update(3, 42, "a", None),
    ];
    let count = updates.len();
    for update in updates {
        publish_update(&js, "albumslow.message", update).await;
    }

    let harness = Harness::new("nice");
    let decoder = SlowTextDecoder(harness.decoder());
    consume_decoded(&js, &stream, &store, &harness, &decoder, count).await;

    let mut albums = harness.port.attached.borrow().clone();
    albums.retain(|files| !files.is_empty());
    assert_eq!(albums, [["photo-1", "photo-3"]]);
    assert_eq!(harness.outbound.sent.borrow().len(), 2);
    settled_consumer_info(&stream, "bridge-test", 0).await;
}

/// A turn that fails leaves the whole album for redelivery, and it is an album
/// again when it comes back.
#[tokio::test]
async fn an_album_whose_turn_fails_is_retried_as_one() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "ALBUMRETRY", std::time::Duration::from_secs(2), &[42]).await;
    for id in [1, 2] {
        publish_update(&js, "albumretry.message", raw_album_update(id, 42, "a", None)).await;
    }

    let harness = Harness::new("nice");
    harness.port.refuse_next_prompts(1);
    consume_deliveries(&js, &stream, &store, &harness, 4).await;

    let album = vec!["photo-1", "photo-2"];
    assert_eq!(*harness.port.attached.borrow(), [album.clone(), album]);
    assert_eq!(harness.outbound.sent.borrow().len(), 1);
    settled_consumer_info(&stream, "bridge-test", 0).await;
}

/// A `/new` sent while an album is still coming in drops it with whatever else
/// the user is leaving behind; one that captions the album starts the new
/// session with it.
#[tokio::test]
async fn a_new_session_drops_the_album_before_it_and_keeps_the_one_it_captions() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "ALBUMNEW", std::time::Duration::from_secs(30), &[42]).await;
    let updates = [
        raw_album_update(1, 42, "a", None),
        raw_album_update(2, 42, "a", None),
        raw_update(3, 42, 42, "/new"),
        raw_album_update(4, 42, "b", Some("/new look")),
        raw_album_update(5, 42, "b", None),
    ];
    let count = updates.len();
    for update in updates {
        publish_update(&js, "albumnew.message", update).await;
    }

    let harness = Harness::new("nice");
    consume_deliveries(&js, &stream, &store, &harness, count).await;

    assert_eq!(prompts(&harness.port), ["look"]);
    assert_eq!(*harness.port.attached.borrow(), [["photo-4", "photo-5"]]);
    settled_consumer_info(&stream, "bridge-test", 0).await;
}

/// A `/new` may caption any file of an album, not only the one that opened its
/// turn. It stops the running turn all the same, and takes the whole album into
/// the new session, ahead of what was already waiting.
#[tokio::test]
async fn a_new_session_on_a_later_file_of_an_album_stops_the_running_turn() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "ALBUMRESCUE", std::time::Duration::from_secs(30), &[42]).await;
    let updates = [
        raw_update(1, 42, 42, "stuck"),
        raw_update(2, 42, 42, "waiting"),
        raw_album_update(3, 42, "a", None),
        raw_album_update(4, 42, "a", Some("/new look")),
    ];
    let count = updates.len();
    for update in updates {
        publish_update(&js, "albumrescue.message", update).await;
    }

    let harness = Harness::new("nice");
    let _never_released = harness.port.hold_prompt("stuck");
    consume_deliveries(&js, &stream, &store, &harness, count).await;

    let asked = prompts(&harness.port);
    assert_eq!(
        asked.iter().filter(|text| *text != "stuck").collect::<Vec<_>>(),
        ["look", "waiting"],
        "the album went ahead of the message waiting before it"
    );
    assert!(
        harness
            .port
            .attached
            .borrow()
            .contains(&vec!["photo-3".to_string(), "photo-4".to_string()]),
        "the album stayed one turn"
    );
    let sent = harness.outbound.sent.borrow().len();
    assert_eq!(sent, 2, "the stuck turn is never answered");
    settled_consumer_info(&stream, "bridge-test", 0).await;
}

/// A `/new` that joins the album the chat is already gathering resets the
/// session that album is about to use. It must not stop the album itself.
#[tokio::test]
async fn a_new_session_on_a_later_file_does_not_stop_its_own_album() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) = consume_fixture(&js, "ALBUMOWN", std::time::Duration::from_secs(30), &[42]).await;
    let updates = [
        raw_album_update(1, 42, "a", None),
        raw_album_update(2, 42, "a", Some("/new look")),
        // Already doing what this one asks, so not stopped by it either.
        raw_update(3, 42, 42, "/new"),
    ];
    let count = updates.len();
    for update in updates {
        publish_update(&js, "albumown.message", update).await;
    }

    let harness = Harness::new("nice");
    consume_deliveries(&js, &stream, &store, &harness, count).await;

    assert_eq!(prompts(&harness.port), ["look"]);
    assert_eq!(*harness.port.attached.borrow(), [["photo-1", "photo-2"]]);
    let sent: Vec<String> = harness
        .outbound
        .sent
        .borrow()
        .iter()
        .map(|(_, text)| text.clone())
        .collect();
    assert_eq!(sent, ["nice", channel_acp_port::NEW_SESSION_ACKNOWLEDGEMENT]);
    settled_consumer_info(&stream, "bridge-test", 0).await;
}

/// The same for an album held back by the turn limit: a `/new` joining it there
/// moves it ahead of other chats' turns, and one that comes after the album was
/// stopped is a turn of its own rather than dropped with it.
#[tokio::test]
async fn a_new_session_joins_an_album_waiting_for_room_unless_it_was_stopped() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (store, stream) =
        consume_fixture(&js, "ALBUMROOM", std::time::Duration::from_secs(30), &[42, 43, 44, 45]).await;
    let updates = [
        raw_update(1, 42, 42, "busy"),
        raw_update(2, 43, 43, "waiting"),
        raw_album_update(3, 44, "a", None),
        raw_album_update(4, 44, "a", Some("/new look")),
        raw_album_update(5, 45, "b", None),
        raw_update(6, 45, 45, "/new"),
        raw_album_update(7, 45, "b", Some("/new again")),
    ];
    let count = updates.len();
    for update in updates {
        publish_update(&js, "albumroom.message", update).await;
    }

    let harness = Harness::new("nice");
    let release_busy = harness.port.hold_prompt("busy");
    let decoder = harness.decoder();
    let pipeline = harness.pipeline(&store, &decoder);
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        stream.get_consumer("bridge-test").await.expect("consumer");
    let messages = consumer.messages().await.expect("messages").take(count);
    let one_turn = TurnLimit::new(std::num::NonZeroUsize::MIN);
    let dead_letters = no_dead_letters(&js).await;

    let release_once_admitted = async {
        while harness.port.prompted.borrow().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // Everything else is admitted and waiting by then.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        release_busy.notify_one();
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        tokio::join!(
            pipeline.consume(messages, std::time::Duration::from_secs(5), one_turn, &dead_letters),
            release_once_admitted
        )
    })
    .await
    .expect("every turn ends");

    assert_eq!(prompts(&harness.port), ["busy", "look", "waiting", "again"]);
    assert_eq!(
        *harness.port.attached.borrow(),
        [vec![], vec!["photo-3", "photo-4"], vec![], vec!["photo-7"]],
        "the stopped album is dropped, and the /new that came after it is not"
    );
    settled_consumer_info(&stream, "bridge-test", 0).await;
}
