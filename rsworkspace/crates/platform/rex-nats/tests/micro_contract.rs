#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use buffa::Message;
use bytes::Bytes;
use futures_util::StreamExt;
use grpc_nats_micro::ContentType;
use grpc_nats_micro::status_codec::{self, ReplyError, ServiceError as ReplyServiceError};
use rex_nats::authorizer::{Authorizer, DefaultAuthorizer, Grant, GrantSet};
use rex_nats::projection::{
    HostRevision, InMemoryProjection, Projection, ProjectionConfig, ProjectionError, ProjectionIdentity,
    ProjectionState, ProjectionStatus, SnapshotId, SnapshotPage, SnapshotRequest, StateEpoch,
};
use rex_nats::rex_client::{
    Reconnect, RexClient, RexClientError, RexConnection, RexEvent, RexEventStream, RexReply, RexRequest,
};
use rex_nats::service::{RexAdapterService, RexAdapterServiceConfig};
use rex_nats::subjects::{AdapterMethod, BlockKey, HostAlias, SessionKey, SubjectTarget};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::test_support::{CoreTestServer, confirm_subscribed};
use trogon_nats::{DottedNatsToken, NatsConfig, NatsTls, connect_with_inbox_prefix};
use trogonai_proto::google::rpc::{Code, ErrorInfo};
use trogonai_proto::rex::v1::*;

const SESSION_KEY: &str = "8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const WINDOW_KEY: &str = "3173db30-c5f2-4c89-b344-d9a4fd7db621";
const BLOCK_KEY: &str = "018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3";
const SESSION_ID: &str = "session:8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const WINDOW_ID: &str = "window:3173db30-c5f2-4c89-b344-d9a4fd7db621";
const BLOCK_ID: &str = "block:018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3";
const OTHER_SESSION_ID: &str = "session:9f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const OTHER_WINDOW_ID: &str = "window:4173db30-c5f2-4c89-b344-d9a4fd7db621";
const OTHER_BLOCK_ID: &str = "block:118f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3";
const OTHER_BLOCK_KEY: &str = "118f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3";
const BOUND: Duration = Duration::from_secs(5);

#[derive(Default)]
struct FakeRex {
    reconnects: AtomicU64,
    reconnect_after_key: bool,
    timeout_create: bool,
    calls: Mutex<Vec<RexRequest>>,
}

impl FakeRex {
    fn calls(&self) -> Vec<RexRequest> {
        self.calls.lock().expect("calls").clone()
    }
}

#[async_trait]
impl RexClient for FakeRex {
    async fn connect(&self) -> Result<RexConnection, RexClientError> {
        Ok(RexConnection {
            host_id: "rex-host-1".to_owned(),
            rex_instance_id: "rex-instance-1".to_owned(),
            api_revision: 31,
            max_message_bytes: 1024 * 1024,
        })
    }

    fn connection_generation(&self) -> Option<u64> {
        Some(self.reconnects.load(Ordering::SeqCst) + 1)
    }

    async fn call_on_generation(&self, generation: u64, request: RexRequest) -> Result<RexReply, RexClientError> {
        if self.connection_generation() != Some(generation) {
            return Err(RexClientError::GenerationChanged);
        }
        self.call(request).await
    }

    async fn call(&self, request: RexRequest) -> Result<RexReply, RexClientError> {
        self.calls.lock().expect("calls").push(request.clone());
        if self.timeout_create
            && matches!(
                request.method.as_str(),
                "session.create" | "session.new_window" | "session.new_split"
            )
        {
            return Err(RexClientError::Timeout);
        }
        if self.reconnect_after_key && request.method.as_str() == "block.event" {
            self.reconnects.fetch_add(1, Ordering::SeqCst);
        }
        let payload = match request.method.as_str() {
            "session.create" => serde_json::json!({
                "session_id": SESSION_ID,
                "initial_windows": [{
                    "window_id": WINDOW_ID,
                    "block_ids": [BLOCK_ID],
                    "revision": 3
                }]
            }),
            "session.new_window" => serde_json::json!({
                "window_id": WINDOW_ID,
                "block_ids": [BLOCK_ID],
                "revision": 4
            }),
            "session.new_split" => serde_json::json!({
                "anchor_id": BLOCK_ID,
                "block_ids": [BLOCK_ID],
                "split_ids": ["split:1"],
                "revision": 5
            }),
            "session.destroy" | "block.close" | "block.event" => serde_json::json!({}),
            "session.set_label" => serde_json::json!({"revision": 6}),
            "session.close_window" => serde_json::json!({"revision": 7}),
            "session.set_window_label" => serde_json::json!({"revision": 8}),
            "session.set_block_label" => serde_json::json!({"revision": 9}),
            "com.superlogical.terminal.format" => serde_json::json!({
                "content": "hello",
                "id": 11,
                "total": 5,
                "eof": true
            }),
            "com.superlogical.terminal.blob_read" => serde_json::json!({
                "id": 11,
                "data": "hello",
                "total": 5,
                "eof": true
            }),
            "com.superlogical.terminal.write" => {
                let written = request
                    .payload
                    .get("args")
                    .and_then(|args| args.get("data"))
                    .and_then(serde_json::Value::as_str)
                    .map_or(0, str::len);
                serde_json::json!({"bytes_written": written})
            }
            "com.superlogical.terminal.program_status" => serde_json::json!({"records": [
                {"id": "build", "owner": {"pid": 123, "name": "cargo"}, "updated_at": "1970-01-01T00:01:00.123Z"},
                {"id": "no-metadata"}
            ]}),
            other => return Err(RexClientError::Call(format!("unexpected method {other}"))),
        };
        Ok(RexReply { seq: 1, payload })
    }

    async fn subscribe_events(&self) -> Result<RexEventStream, RexClientError> {
        Ok(Box::pin(
            futures_util::stream::empty::<Result<RexEvent, RexClientError>>(),
        ))
    }

    fn reconnect_signal(&self) -> rex_nats::rex_client::ReconnectSignal {
        Box::pin(futures_util::stream::empty::<Reconnect>())
    }
}

struct FakeProjection {
    status_reads: AtomicUsize,
    state_epoch: Mutex<StateEpoch>,
    identity: Option<ProjectionIdentity>,
    session: SessionSnapshot,
    page_bytes: usize,
}

impl Default for FakeProjection {
    fn default() -> Self {
        Self {
            status_reads: AtomicUsize::new(0),
            state_epoch: Mutex::new(StateEpoch::new("epoch-1").expect("epoch")),
            identity: None,
            session: session_snapshot(),
            page_bytes: usize::MAX,
        }
    }
}

fn block_summary() -> BlockSummary {
    BlockSummary {
        block_id: Some(BLOCK_ID.to_owned()),
        session_id: Some(SESSION_ID.to_owned()),
        window_id: Some(WINDOW_ID.to_owned()),
        display_name: Some("shell".to_owned()),
        placement: Some(BlockPlacement::Placed.into()),
        ..BlockSummary::default()
    }
}

fn session_snapshot() -> SessionSnapshot {
    SessionSnapshot {
        session_id: Some(SESSION_ID.to_owned()),
        display_name: Some("work".to_owned()),
        session_revision: Some(12),
        view: buffa::MessageField::some(SessionView {
            session_id: Some(SESSION_ID.to_owned()),
            display_name: Some("work".to_owned()),
            revision: Some(12),
            active_window_id: Some(WINDOW_ID.to_owned()),
            windows: vec![WindowView {
                window_id: Some(WINDOW_ID.to_owned()),
                display_name: Some("main".to_owned()),
                focused_block_id: Some(BLOCK_ID.to_owned()),
                layers: vec![LayerView {
                    blocks: vec![block_summary()],
                    ..LayerView::default()
                }],
                ..WindowView::default()
            }],
        }),
        blocks: vec![BlockState {
            block: buffa::MessageField::some(block_summary()),
            ..BlockState::default()
        }],
    }
}

#[async_trait]
impl Projection for FakeProjection {
    fn status(&self) -> ProjectionStatus {
        self.status_reads.fetch_add(1, Ordering::Relaxed);
        ProjectionStatus {
            connection_generation: Some(1),
            state_epoch: self.state_epoch(),
            host_revision: self.host_revision(),
            state: self.state(),
            identity: self.identity.clone(),
        }
    }

    fn state(&self) -> ProjectionState {
        ProjectionState::Live
    }

    fn host_revision(&self) -> HostRevision {
        HostRevision::new(41)
    }

    fn state_epoch(&self) -> StateEpoch {
        self.state_epoch.lock().expect("epoch").clone()
    }

    async fn snapshot(&self, request: SnapshotRequest) -> Result<SnapshotPage, ProjectionError> {
        let payload = if request.session.is_some() {
            self.session.encode_to_vec()
        } else {
            HostSnapshot {
                host_id: Some("rex-host-1".to_owned()),
                rex_instance_id: Some("rex-instance-1".to_owned()),
                rex_version: Some("1.0.1".to_owned()),
                api_revision: Some(31),
                sessions: vec![self.session.clone()],
            }
            .encode_to_vec()
        };
        let snapshot_id = SnapshotId::new("snapshot-1")?;
        if request.part > 0 && request.snapshot_id.as_ref() != Some(&snapshot_id) {
            return Err(ProjectionError::SnapshotExpired);
        }
        let mut pages = payload.chunks(self.page_bytes);
        let parts = u32::try_from(pages.len()).expect("page count");
        let page = pages.nth(request.part as usize).ok_or(ProjectionError::InvalidPart {
            part: request.part,
            parts,
        })?;
        Ok(SnapshotPage {
            snapshot_id,
            state_epoch: StateEpoch::new("epoch-1")?,
            host_revision: HostRevision::new(40),
            rex_instance_id: "rex-instance-1".to_owned(),
            part: request.part,
            parts,
            sha256: "unused-in-tests".to_owned(),
            payload: Bytes::copy_from_slice(page),
        })
    }
}

fn service_config() -> RexAdapterServiceConfig {
    RexAdapterServiceConfig::new(
        HostAlias::new("host-a").expect("host"),
        "rex-host-1",
        "rex-instance-1",
        "1.0.1",
        31,
    )
    .with_api_revisions(31, 31)
    .with_adapter_version("0.1.0")
}

async fn connect(server: &CoreTestServer, principal: &str) -> async_nats::Client {
    let config = NatsConfig::from_url(server.address()).with_tls(NatsTls::Disabled);
    let prefix = DottedNatsToken::new(format!("_INBOX.rex.{principal}")).expect("inbox prefix");
    connect_with_inbox_prefix(&config, BOUND, &prefix)
        .await
        .expect("connect")
}

async fn start_service(
    rex: Arc<FakeRex>,
    projection: Arc<dyn Projection>,
    authorizer: Arc<dyn Authorizer>,
) -> (CoreTestServer, async_nats::Client, async_nats::service::Service) {
    let server = CoreTestServer::start().await;
    let client = connect(&server, "service.rex-adapter-host-a").await;
    let service = RexAdapterService::new(service_config(), rex, projection, authorizer)
        .serve(&client)
        .await
        .expect("serve");
    confirm_subscribed(&client)
        .await
        .expect("confirm service subscriptions");
    (server, client, service)
}

fn subject(principal: &str, suffix: &str, method: AdapterMethod) -> String {
    format!("rex.v1.host.host-a.requests.{principal}{suffix}.RexAdapter.{method}")
}

fn session_suffix() -> String {
    format!(".session.{SESSION_KEY}")
}

fn window_suffix() -> String {
    format!(".window.{WINDOW_KEY}")
}

fn block_suffix() -> String {
    format!(".block.{BLOCK_KEY}")
}

async fn request_raw<Req: Message>(
    client: &async_nats::Client,
    subject_name: String,
    request: &Req,
) -> Result<async_nats::Message, String> {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Content-Type", ContentType::Protobuf.header_value());
    client
        .request_with_headers(subject_name, headers, request.encode_to_vec().into())
        .await
        .map_err(|error| error.to_string())
}

async fn call<Req, Resp>(client: &async_nats::Client, subject_name: String, request: &Req) -> Resp
where
    Req: Message,
    Resp: Message + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let message = request_raw(client, subject_name, request).await.expect("reply");
    status_codec::decode_reply::<Resp>(message.headers.as_ref(), &message.payload, ContentType::Protobuf)
        .expect("successful response")
}

async fn call_error<Req, Resp>(client: &async_nats::Client, subject_name: String, request: &Req) -> ReplyServiceError
where
    Req: Message,
    Resp: Message + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let message = request_raw(client, subject_name, request).await.expect("reply");
    match status_codec::decode_reply::<Resp>(message.headers.as_ref(), &message.payload, ContentType::Protobuf) {
        Err(ReplyError::Service(error)) => error,
        other => panic!("expected service fault, got {other:?}"),
    }
}

fn error_info(error: &ReplyServiceError) -> ErrorInfo {
    error
        .status()
        .details
        .first()
        .and_then(|detail| detail.unpack_if::<ErrorInfo>(ErrorInfo::TYPE_URL).ok().flatten())
        .expect("ErrorInfo")
}

async fn assert_no_reply(client: &async_nats::Client, subject_name: String, reply: String, payload: Bytes) {
    let mut replies = client.subscribe(reply.clone()).await.expect("reply subscription");
    confirm_subscribed(client).await.expect("confirm reply subscription");
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Content-Type", ContentType::Protobuf.header_value());
    client
        .publish_with_reply_and_headers(subject_name, reply, headers, payload)
        .await
        .expect("publish");
    let received = tokio::time::timeout(Duration::from_millis(500), async {
        while let Some(message) = replies.next().await {
            if message.status.is_none() {
                return Some(message);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();
    assert!(
        received.is_none(),
        "request must not receive an application reply: {received:?}"
    );
}

fn grant(method: AdapterMethod, target: SubjectTarget) -> Grant {
    Grant::new(
        SubjectPrincipal::from_tokens("agent", "build-agent").expect("principal"),
        method,
        target,
    )
}

fn block_grants(methods: &[AdapterMethod]) -> Arc<dyn Authorizer> {
    let block = SubjectTarget::Block(BlockKey::new(BLOCK_KEY).expect("block"));
    Arc::new(DefaultAuthorizer::new(GrantSet::new(
        methods
            .iter()
            .copied()
            .map(|method| grant(method, block.clone()))
            .collect(),
    )))
}

#[tokio::test]
async fn every_rpc_routes_on_its_declared_subject_form() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let authorizer = block_grants(&[
        AdapterMethod::ReadScreen,
        AdapterMethod::SendInput,
        AdapterMethod::SendKeys,
    ]);
    let (_server, _service_client, service) = start_service(rex.clone(), projection, authorizer).await;
    let principal = "agent.build-agent";
    let client = connect(&_server, principal).await;

    let sessions: ListSessionsResponse = call(
        &client,
        subject(principal, "", AdapterMethod::ListSessions),
        &ListSessionsRequest::default(),
    )
    .await;
    assert_eq!(sessions.sessions[0].session_id.as_deref(), Some(SESSION_ID));

    let opened: OpenSessionResponse = call(
        &client,
        subject(principal, "", AdapterMethod::OpenSession),
        &OpenSessionRequest {
            display_name: Some("work".to_owned()),
            idempotency_key: Some("open-session-1".to_owned()),
            ..OpenSessionRequest::default()
        },
    )
    .await;
    assert_eq!(opened.session_id.as_deref(), Some(SESSION_ID));

    let status: GetHostStatusResponse = call(
        &client,
        subject(principal, "", AdapterMethod::GetHostStatus),
        &GetHostStatusRequest::default(),
    )
    .await;
    assert_eq!(status.host_id.as_deref(), Some("rex-host-1"));
    assert_eq!(status.api_revision, Some(31));
    assert_eq!(status.state_epoch.as_deref(), Some("epoch-1"));

    let snapshot: GetStateSnapshotResponse = call(
        &client,
        subject(principal, "", AdapterMethod::GetStateSnapshot),
        &GetStateSnapshotRequest::default(),
    )
    .await;
    assert_eq!(snapshot.snapshot_id.as_deref(), Some("snapshot-1"));

    let session_snapshot_response: GetStateSnapshotResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::GetStateSnapshot),
        &GetStateSnapshotRequest {
            session_id: Some(SESSION_ID.to_owned()),
            ..GetStateSnapshotRequest::default()
        },
    )
    .await;
    assert_eq!(session_snapshot_response.part, Some(0));

    let windows: ListWindowsResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::ListWindows),
        &ListWindowsRequest {
            session_id: Some(SESSION_ID.to_owned()),
            ..ListWindowsRequest::default()
        },
    )
    .await;
    assert_eq!(windows.windows[0].window_id.as_deref(), Some(WINDOW_ID));

    let blocks: ListBlocksResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::ListBlocks),
        &ListBlocksRequest {
            session_id: Some(SESSION_ID.to_owned()),
            ..ListBlocksRequest::default()
        },
    )
    .await;
    assert_eq!(blocks.blocks[0].block_id.as_deref(), Some(BLOCK_ID));

    let open_window: OpenWindowResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::OpenWindow),
        &OpenWindowRequest {
            session_id: Some(SESSION_ID.to_owned()),
            idempotency_key: Some("open-window-1".to_owned()),
            ..OpenWindowRequest::default()
        },
    )
    .await;
    assert_eq!(open_window.window_id.as_deref(), Some(WINDOW_ID));

    let open_pane: OpenPaneResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::OpenPane),
        &OpenPaneRequest {
            session_id: Some(SESSION_ID.to_owned()),
            anchor_id: Some(BLOCK_ID.to_owned()),
            direction: Some(SplitDirection::Horizontal.into()),
            side: Some(SplitSide::After.into()),
            layout: buffa::MessageField::some(LayoutNode {
                node: Some(trogonai_proto::rex::v1::__buffa::oneof::layout_node::Node::Block(
                    Box::new(BlockSpec {
                        flavor: Some("com.superlogical.terminal.shell".to_owned()),
                        ..BlockSpec::default()
                    }),
                )),
            }),
            idempotency_key: Some("open-pane-1".to_owned()),
            ..OpenPaneRequest::default()
        },
    )
    .await;
    assert_eq!(open_pane.split_ids, vec!["split:1".to_owned()]);

    let _: CloseSessionResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::CloseSession),
        &CloseSessionRequest {
            session_id: Some(SESSION_ID.to_owned()),
            ..CloseSessionRequest::default()
        },
    )
    .await;
    let renamed_session: RenameSessionResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::RenameSession),
        &RenameSessionRequest {
            session_id: Some(SESSION_ID.to_owned()),
            display_name: Some("renamed".to_owned()),
            ..RenameSessionRequest::default()
        },
    )
    .await;
    assert_eq!(renamed_session.session_revision, Some(6));

    let closed_window: CloseWindowResponse = call(
        &client,
        subject(principal, &window_suffix(), AdapterMethod::CloseWindow),
        &CloseWindowRequest {
            session_id: Some(SESSION_ID.to_owned()),
            window_id: Some(WINDOW_ID.to_owned()),
            ..CloseWindowRequest::default()
        },
    )
    .await;
    assert_eq!(closed_window.session_revision, Some(7));
    let renamed_window: RenameWindowResponse = call(
        &client,
        subject(principal, &window_suffix(), AdapterMethod::RenameWindow),
        &RenameWindowRequest {
            session_id: Some(SESSION_ID.to_owned()),
            window_id: Some(WINDOW_ID.to_owned()),
            display_name: Some("renamed".to_owned()),
            ..RenameWindowRequest::default()
        },
    )
    .await;
    assert_eq!(renamed_window.session_revision, Some(8));

    let _: CloseBlockResponse = call(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::CloseBlock),
        &CloseBlockRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            ..CloseBlockRequest::default()
        },
    )
    .await;
    let screen: ReadScreenResponse = call(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::ReadScreen),
        &ReadScreenRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            ..ReadScreenRequest::default()
        },
    )
    .await;
    assert_eq!(screen.content.as_deref(), Some("hello"));

    let input: SendInputResponse = call(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::SendInput),
        &SendInputRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            text: Some("ls\n".to_owned()),
            ..SendInputRequest::default()
        },
    )
    .await;
    assert_eq!(input.bytes_written, Some(3));

    let keys: SendKeysResponse = call(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::SendKeys),
        &SendKeysRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            keys: vec![
                KeyStroke {
                    key: Some(trogonai_proto::rex::v1::key_stroke::Key::Character("c".to_owned())),
                    mods: Modifiers {
                        ctrl: Some(true),
                        ..Modifiers::default()
                    }
                    .into(),
                    action: Some(KeyAction::PRESS.into()),
                },
                KeyStroke {
                    key: Some(trogonai_proto::rex::v1::key_stroke::Key::Named(
                        NamedKey::KEY_ENTER.into(),
                    )),
                    action: Some(KeyAction::PRESS_RELEASE.into()),
                    ..KeyStroke::default()
                },
            ],
            ..SendKeysRequest::default()
        },
    )
    .await;
    assert_eq!(keys.accepted_keys, Some(2));

    let renamed_block: RenameBlockResponse = call(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::RenameBlock),
        &RenameBlockRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            display_name: Some("renamed".to_owned()),
            ..RenameBlockRequest::default()
        },
    )
    .await;
    assert_eq!(renamed_block.session_revision, Some(9));

    let program_status: GetProgramStatusResponse = call(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::GetProgramStatus),
        &GetProgramStatusRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            ..GetProgramStatusRequest::default()
        },
    )
    .await;
    assert_eq!(program_status.session_id.as_deref(), Some(SESSION_ID));

    let calls = rex.calls();
    let payload = |method: &str| {
        &calls
            .iter()
            .find(|call| call.method.as_str() == method)
            .expect("Rex call")
            .payload
    };
    assert_eq!(payload("session.create")["label"], "work");
    let window = payload("session.new_window");
    assert_eq!(window.get("layout"), Some(&serde_json::Value::Null));
    assert_eq!(window["focus"], true);
    let split = payload("session.new_split");
    assert_eq!(split["direction"], "horizontal");
    assert_eq!(split["side"], "after");
    assert_eq!(split["focus"], false);
    assert_eq!(
        split["layout"],
        serde_json::json!({"block": {"flavor": "com.superlogical.terminal.shell"}})
    );
    assert_eq!(payload("com.superlogical.terminal.write")["args"]["data"], "ls\n");
    let key_events: Vec<_> = calls
        .iter()
        .filter(|request| request.method.as_str() == "block.event")
        .map(|request| &request.payload["event"]["payload"])
        .collect();
    assert_eq!(key_events.len(), 2);
    assert_eq!(key_events[0]["key"], "key_c");
    assert_eq!(key_events[0]["mods"], "ctrl");
    assert_eq!(key_events[1]["key"], "enter");
    assert_eq!(key_events[1]["action"], "press");

    service.stop().await.expect("stop");
}

#[tokio::test]
async fn discovery_reports_adapter_identity_and_all_subject_forms() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let (_server, client, service) = start_service(rex, projection, Arc::new(DefaultAuthorizer::default())).await;

    let info = client
        .request("$SRV.INFO.RexAdapter", Bytes::new())
        .await
        .expect("info");
    let info: serde_json::Value = serde_json::from_slice(&info.payload).expect("json");
    assert_eq!(info["metadata"]["host_alias"], "host-a");
    assert_eq!(info["metadata"]["host_id"], "rex-host-1");
    assert_eq!(info["metadata"]["rex_version"], "1.0.1");
    assert_eq!(info["metadata"]["adapter_version"], "0.1.0");
    assert_eq!(info["metadata"]["api_revision"], "31");
    let endpoints = info["endpoints"].as_array().expect("endpoints");
    assert_eq!(endpoints.len(), 19);
    assert!(
        endpoints
            .iter()
            .any(|endpoint| { endpoint["subject"] == "rex.v1.host.host-a.requests.*.*.RexAdapter.GetStateSnapshot" })
    );
    assert!(endpoints.iter().any(|endpoint| {
        endpoint["subject"] == "rex.v1.host.host-a.requests.*.*.session.*.RexAdapter.GetStateSnapshot"
    }));
    assert!(endpoints.iter().all(|endpoint| endpoint["queue_group"] == "q"));

    service.stop().await.expect("stop");
}

#[tokio::test]
async fn malformed_principal_is_rejected_before_body_decode() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let (_server, _service_client, service) =
        start_service(rex.clone(), projection, Arc::new(DefaultAuthorizer::default())).await;
    let client = connect(&_server, "agent.build-agent").await;

    let reply = "_INBOX.rex.agent.build-agent.probe".to_owned();
    assert_no_reply(
        &client,
        "rex.v1.host.host-a.requests.user.alice.RexAdapter.ListSessions".to_owned(),
        reply,
        Bytes::from_static(&[255]),
    )
    .await;
    assert!(rex.calls().is_empty());
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn reply_inbox_for_another_principal_is_dropped() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let (_server, _service_client, service) =
        start_service(rex.clone(), projection, Arc::new(DefaultAuthorizer::default())).await;
    let client = connect(&_server, "agent.build-agent").await;

    let request = ListSessionsRequest::default();
    assert_no_reply(
        &client,
        subject("agent.build-agent", "", AdapterMethod::ListSessions),
        "_INBOX.rex.agent.other-agent.probe".to_owned(),
        Bytes::from(request.encode_to_vec()),
    )
    .await;
    assert!(rex.calls().is_empty());
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn caller_cannot_impersonate_another_principal() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let (_server, _service_client, service) =
        start_service(rex.clone(), projection, Arc::new(DefaultAuthorizer::default())).await;
    let client = connect(&_server, "agent.build-agent").await;
    let request = ListSessionsRequest::default();

    assert_no_reply(
        &client,
        subject("agent.other-agent", "", AdapterMethod::ListSessions),
        "_INBOX.rex.agent.build-agent.probe".to_owned(),
        Bytes::from(request.encode_to_vec()),
    )
    .await;
    assert!(rex.calls().is_empty());
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn context_assertions_must_match_the_served_host_and_epoch() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let (_server, _service_client, service) =
        start_service(rex, projection, Arc::new(DefaultAuthorizer::default())).await;
    let client = connect(&_server, "agent.build-agent").await;
    let subject = subject("agent.build-agent", "", AdapterMethod::GetHostStatus);

    let wrong_host = call_error::<_, GetHostStatusResponse>(
        &client,
        subject.clone(),
        &GetHostStatusRequest {
            context: buffa::MessageField::some(RequestContext {
                host_id: Some("other-host".to_owned()),
                ..RequestContext::default()
            }),
        },
    )
    .await;
    assert_eq!(wrong_host.code().code(), Code::NOT_FOUND);
    assert_eq!(error_info(&wrong_host).reason, "HOST_NOT_FOUND");

    let wrong_epoch = call_error::<_, GetHostStatusResponse>(
        &client,
        subject,
        &GetHostStatusRequest {
            context: buffa::MessageField::some(RequestContext {
                state_epoch: Some("old-epoch".to_owned()),
                ..RequestContext::default()
            }),
        },
    )
    .await;
    assert_eq!(wrong_epoch.code().code(), Code::FAILED_PRECONDITION);
    assert_eq!(error_info(&wrong_epoch).reason, "STATE_EPOCH_MISMATCH");

    service.stop().await.expect("stop");
}

#[tokio::test]
async fn unknown_method_has_no_responder() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let (_server, _service_client, service) =
        start_service(rex, projection, Arc::new(DefaultAuthorizer::default())).await;
    let client = connect(&_server, "agent.build-agent").await;

    assert_no_reply(
        &client,
        "rex.v1.host.host-a.requests.agent.build-agent.RexAdapter.Unknown".to_owned(),
        "_INBOX.rex.agent.build-agent.probe".to_owned(),
        Bytes::from_static(&[255]),
    )
    .await;
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn target_mismatch_is_rejected_before_rex() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let authorizer = block_grants(&[AdapterMethod::SendInput]);
    let (_server, _service_client, service) = start_service(rex.clone(), projection, authorizer).await;
    let client = connect(&_server, "agent.build-agent").await;

    let error = call_error::<_, SendInputResponse>(
        &client,
        subject("agent.build-agent", &block_suffix(), AdapterMethod::SendInput),
        &SendInputRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(OTHER_BLOCK_ID.to_owned()),
            text: Some("not sent".to_owned()),
            ..SendInputRequest::default()
        },
    )
    .await;
    assert_eq!(error.code().code(), Code::INVALID_ARGUMENT);
    let info = error_info(&error);
    assert_eq!(info.reason, "TARGET_MISMATCH");
    assert_eq!(info.domain, "trogonai.rex.v1");
    assert!(rex.calls().is_empty());
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn every_targeted_method_rejects_a_payload_target_mismatch() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let authorizer = block_grants(&[
        AdapterMethod::ReadScreen,
        AdapterMethod::SendInput,
        AdapterMethod::SendKeys,
    ]);
    let (_server, _service_client, service) = start_service(rex.clone(), projection, authorizer).await;
    let client = connect(&_server, "agent.build-agent").await;
    let principal = "agent.build-agent";
    let session = session_suffix();
    let window = window_suffix();
    let block = block_suffix();

    assert_target_mismatch::<ListWindowsResponse>(
        &client,
        subject(principal, &session, AdapterMethod::ListWindows),
        ListWindowsRequest {
            session_id: Some(OTHER_SESSION_ID.to_owned()),
            ..ListWindowsRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<ListBlocksResponse>(
        &client,
        subject(principal, &session, AdapterMethod::ListBlocks),
        ListBlocksRequest {
            session_id: Some(OTHER_SESSION_ID.to_owned()),
            ..ListBlocksRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<OpenWindowResponse>(
        &client,
        subject(principal, &session, AdapterMethod::OpenWindow),
        OpenWindowRequest {
            session_id: Some(OTHER_SESSION_ID.to_owned()),
            ..OpenWindowRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<OpenPaneResponse>(
        &client,
        subject(principal, &session, AdapterMethod::OpenPane),
        OpenPaneRequest {
            session_id: Some(OTHER_SESSION_ID.to_owned()),
            ..OpenPaneRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<CloseSessionResponse>(
        &client,
        subject(principal, &session, AdapterMethod::CloseSession),
        CloseSessionRequest {
            session_id: Some(OTHER_SESSION_ID.to_owned()),
            ..CloseSessionRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<RenameSessionResponse>(
        &client,
        subject(principal, &session, AdapterMethod::RenameSession),
        RenameSessionRequest {
            session_id: Some(OTHER_SESSION_ID.to_owned()),
            display_name: Some("renamed".to_owned()),
            ..RenameSessionRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<GetStateSnapshotResponse>(
        &client,
        subject(principal, &session, AdapterMethod::GetStateSnapshot),
        GetStateSnapshotRequest {
            session_id: Some(OTHER_SESSION_ID.to_owned()),
            ..GetStateSnapshotRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<CloseWindowResponse>(
        &client,
        subject(principal, &window, AdapterMethod::CloseWindow),
        CloseWindowRequest {
            session_id: Some(SESSION_ID.to_owned()),
            window_id: Some(OTHER_WINDOW_ID.to_owned()),
            ..CloseWindowRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<RenameWindowResponse>(
        &client,
        subject(principal, &window, AdapterMethod::RenameWindow),
        RenameWindowRequest {
            session_id: Some(SESSION_ID.to_owned()),
            window_id: Some(OTHER_WINDOW_ID.to_owned()),
            display_name: Some("renamed".to_owned()),
            ..RenameWindowRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<CloseBlockResponse>(
        &client,
        subject(principal, &block, AdapterMethod::CloseBlock),
        CloseBlockRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(OTHER_BLOCK_ID.to_owned()),
            ..CloseBlockRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<ReadScreenResponse>(
        &client,
        subject(principal, &block, AdapterMethod::ReadScreen),
        ReadScreenRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(OTHER_BLOCK_ID.to_owned()),
            ..ReadScreenRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<SendInputResponse>(
        &client,
        subject(principal, &block, AdapterMethod::SendInput),
        SendInputRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(OTHER_BLOCK_ID.to_owned()),
            text: Some("not sent".to_owned()),
            ..SendInputRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<SendKeysResponse>(
        &client,
        subject(principal, &block, AdapterMethod::SendKeys),
        SendKeysRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(OTHER_BLOCK_ID.to_owned()),
            ..SendKeysRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<RenameBlockResponse>(
        &client,
        subject(principal, &block, AdapterMethod::RenameBlock),
        RenameBlockRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(OTHER_BLOCK_ID.to_owned()),
            display_name: Some("renamed".to_owned()),
            ..RenameBlockRequest::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_target_mismatch::<GetProgramStatusResponse>(
        &client,
        subject(principal, &block, AdapterMethod::GetProgramStatus),
        GetProgramStatusRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(OTHER_BLOCK_ID.to_owned()),
            ..GetProgramStatusRequest::default()
        }
        .encode_to_vec(),
    )
    .await;

    assert!(rex.calls().is_empty());
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn read_only_dashboard_cannot_read_screen_or_send_input() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let (_server, _service_client, service) =
        start_service(rex.clone(), projection, Arc::new(DefaultAuthorizer::default())).await;
    let dashboard = "person.dashboard-viewer";
    let client = connect(&_server, dashboard).await;

    let _: ListSessionsResponse = call(
        &client,
        subject(dashboard, "", AdapterMethod::ListSessions),
        &ListSessionsRequest::default(),
    )
    .await;
    let _: GetStateSnapshotResponse = call(
        &client,
        subject(dashboard, "", AdapterMethod::GetStateSnapshot),
        &GetStateSnapshotRequest::default(),
    )
    .await;

    for (method, request) in [
        (
            AdapterMethod::ReadScreen,
            ReadScreenRequest {
                session_id: Some(SESSION_ID.to_owned()),
                block_id: Some(BLOCK_ID.to_owned()),
                ..ReadScreenRequest::default()
            }
            .encode_to_vec(),
        ),
        (
            AdapterMethod::SendInput,
            SendInputRequest {
                session_id: Some(SESSION_ID.to_owned()),
                block_id: Some(BLOCK_ID.to_owned()),
                text: Some("whoami\n".to_owned()),
                ..SendInputRequest::default()
            }
            .encode_to_vec(),
        ),
    ] {
        let message = request_raw_bytes(
            &client,
            subject(dashboard, &block_suffix(), method),
            Bytes::from(request),
        )
        .await
        .expect("reply");
        let error = match method {
            AdapterMethod::ReadScreen => decode_error::<ReadScreenResponse>(&message),
            _ => decode_error::<SendInputResponse>(&message),
        };
        assert_eq!(error.code().code(), Code::PERMISSION_DENIED);
        let info = error_info(&error);
        assert_eq!(info.domain, "trogonai.rex.v1");
        assert_eq!(
            info.reason,
            if method == AdapterMethod::ReadScreen {
                "METHOD_NOT_ALLOWED"
            } else {
                "INPUT_NOT_ALLOWED"
            }
        );
    }
    assert!(rex.calls().is_empty());
    service.stop().await.expect("stop");
}

async fn request_raw_bytes(
    client: &async_nats::Client,
    subject_name: String,
    payload: Bytes,
) -> Result<async_nats::Message, String> {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Content-Type", ContentType::Protobuf.header_value());
    client
        .request_with_headers(subject_name, headers, payload)
        .await
        .map_err(|error| error.to_string())
}

fn decode_error<Resp>(message: &async_nats::Message) -> ReplyServiceError
where
    Resp: Message + serde::de::DeserializeOwned + std::fmt::Debug,
{
    match status_codec::decode_reply::<Resp>(message.headers.as_ref(), &message.payload, ContentType::Protobuf) {
        Err(ReplyError::Service(error)) => error,
        other => panic!("expected service fault, got {other:?}"),
    }
}

async fn assert_target_mismatch<Resp>(client: &async_nats::Client, subject_name: String, payload: Vec<u8>)
where
    Resp: Message + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let message = request_raw_bytes(client, subject_name, Bytes::from(payload))
        .await
        .expect("reply");
    let error = decode_error::<Resp>(&message);
    assert_eq!(error.code().code(), Code::INVALID_ARGUMENT);
    assert_eq!(error_info(&error).reason, "TARGET_MISMATCH");
}

#[tokio::test]
async fn session_grant_applies_only_to_the_payload_session() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let session = SessionKey::new(SESSION_KEY).expect("session");
    let authorizer = Arc::new(DefaultAuthorizer::new(GrantSet::new(vec![Grant::new(
        SubjectPrincipal::from_tokens("agent", "build-agent").expect("principal"),
        AdapterMethod::SendInput,
        SubjectTarget::Session(session),
    )])));
    let (_server, _service_client, service) = start_service(rex.clone(), projection, authorizer).await;
    let client = connect(&_server, "agent.build-agent").await;

    let accepted: SendInputResponse = call(
        &client,
        subject("agent.build-agent", &block_suffix(), AdapterMethod::SendInput),
        &SendInputRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            text: Some("ok".to_owned()),
            ..SendInputRequest::default()
        },
    )
    .await;
    assert_eq!(accepted.bytes_written, Some(2));

    let error = call_error::<_, SendInputResponse>(
        &client,
        subject("agent.build-agent", &block_suffix(), AdapterMethod::SendInput),
        &SendInputRequest {
            session_id: Some(OTHER_SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            text: Some("denied".to_owned()),
            ..SendInputRequest::default()
        },
    )
    .await;
    assert_eq!(error.code().code(), Code::PERMISSION_DENIED);
    assert_eq!(error_info(&error).reason, "INPUT_NOT_ALLOWED");
    assert_eq!(rex.calls().len(), 1);
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn session_grant_requires_the_block_to_belong_to_that_session() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let session = SessionKey::new(SESSION_KEY).expect("session");
    let authorizer = Arc::new(DefaultAuthorizer::new(GrantSet::new(vec![Grant::new(
        SubjectPrincipal::from_tokens("agent", "build-agent").expect("principal"),
        AdapterMethod::SendInput,
        SubjectTarget::Session(session),
    )])));
    let (_server, _service_client, service) = start_service(rex.clone(), projection, authorizer).await;
    let client = connect(&_server, "agent.build-agent").await;
    let other_block = format!(".block.{OTHER_BLOCK_KEY}");

    let error = call_error::<_, SendInputResponse>(
        &client,
        subject("agent.build-agent", &other_block, AdapterMethod::SendInput),
        &SendInputRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(OTHER_BLOCK_ID.to_owned()),
            text: Some("denied".to_owned()),
            ..SendInputRequest::default()
        },
    )
    .await;

    assert_eq!(error.code().code(), Code::PERMISSION_DENIED);
    assert_eq!(error_info(&error).reason, "INPUT_NOT_ALLOWED");
    assert!(rex.calls().is_empty());
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn service_review_forwards_undoable_session_and_window_closes() {
    let rex = Arc::new(FakeRex::default());
    let (server, _service_client, service) =
        start_service(rex.clone(), Arc::new(FakeProjection::default()), block_grants(&[])).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let _: CloseWindowResponse = call(
        &client,
        subject(principal, &window_suffix(), AdapterMethod::CloseWindow),
        &CloseWindowRequest {
            session_id: Some(SESSION_ID.to_owned()),
            window_id: Some(WINDOW_ID.to_owned()),
            undoable: Some(true),
            ..CloseWindowRequest::default()
        },
    )
    .await;
    let _: CloseSessionResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::CloseSession),
        &CloseSessionRequest {
            session_id: Some(SESSION_ID.to_owned()),
            undoable: Some(true),
            ..CloseSessionRequest::default()
        },
    )
    .await;
    let calls = rex.calls();
    assert_eq!(calls.len(), 2);
    for request in calls {
        assert_eq!(request.payload["undoable"], true, "{}", request.method.as_str());
    }
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn service_review_rejects_unsupported_undo_duration_before_closing_block() {
    let rex = Arc::new(FakeRex::default());
    let (server, _service_client, service) =
        start_service(rex.clone(), Arc::new(FakeProjection::default()), block_grants(&[])).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let error = call_error::<_, CloseBlockResponse>(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::CloseBlock),
        &CloseBlockRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            undoable_for_secs: Some(15),
            ..CloseBlockRequest::default()
        },
    )
    .await;
    assert_eq!(error.code().code(), Code::UNIMPLEMENTED);
    assert!(rex.calls().is_empty());
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn service_review_list_blocks_intersects_window_and_placement() {
    let mut projection = FakeProjection::default();
    for (id, window, placement) in [
        (OTHER_BLOCK_ID, Some(OTHER_WINDOW_ID), BlockPlacement::Placed),
        ("block:detached", None, BlockPlacement::Detached),
    ] {
        projection.session.blocks.push(BlockState {
            block: buffa::MessageField::some(BlockSummary {
                block_id: Some(id.to_owned()),
                window_id: window.map(str::to_owned),
                placement: Some(placement.into()),
                ..block_summary()
            }),
            ..BlockState::default()
        });
    }
    let (server, _service_client, service) =
        start_service(Arc::new(FakeRex::default()), Arc::new(projection), block_grants(&[])).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    for (window, placement, expected) in [
        (Some(WINDOW_ID), None, vec![BLOCK_ID]),
        (None, Some(BlockPlacement::Detached), vec!["block:detached"]),
        (
            Some(OTHER_WINDOW_ID),
            Some(BlockPlacement::Placed),
            vec![OTHER_BLOCK_ID],
        ),
        (Some(WINDOW_ID), Some(BlockPlacement::Detached), vec![]),
        (
            None,
            Some(BlockPlacement::BlockPlacementUnspecified),
            vec![BLOCK_ID, OTHER_BLOCK_ID, "block:detached"],
        ),
    ] {
        let response: ListBlocksResponse = call(
            &client,
            subject(principal, &session_suffix(), AdapterMethod::ListBlocks),
            &ListBlocksRequest {
                session_id: Some(SESSION_ID.to_owned()),
                window_id: window.map(str::to_owned),
                placement: placement.map(Into::into),
                ..ListBlocksRequest::default()
            },
        )
        .await;
        let ids: Vec<_> = response
            .blocks
            .iter()
            .filter_map(|block| block.block_id.as_deref())
            .collect();
        assert_eq!(ids, expected);
    }
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn service_review_live_status_reads_one_projection_position() {
    let projection = Arc::new(FakeProjection::default());
    let (server, _service_client, service) =
        start_service(Arc::new(FakeRex::default()), projection.clone(), block_grants(&[])).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let status: GetHostStatusResponse = call(
        &client,
        subject(principal, "", AdapterMethod::GetHostStatus),
        &GetHostStatusRequest::default(),
    )
    .await;
    assert_eq!(status.host_revision, Some(41));
    assert_eq!(projection.status_reads.load(Ordering::Relaxed), 1);
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn rex_contract_only_the_creating_principal_can_resume_a_snapshot() {
    let projection = InMemoryProjection::with_config(
        StateEpoch::new("epoch-1").expect("epoch"),
        "rex-instance-1",
        ProjectionConfig {
            snapshot_page_bytes: 4,
            ..ProjectionConfig::default()
        },
    );
    projection.set_live();
    let (server, _service_client, service) =
        start_service(Arc::new(FakeRex::default()), Arc::new(projection), block_grants(&[])).await;
    let owner = "agent.build-agent";
    let target = |principal| subject(principal, "", AdapterMethod::GetStateSnapshot);
    let client = connect(&server, owner).await;
    let first: GetStateSnapshotResponse = call(&client, target(owner), &GetStateSnapshotRequest::default()).await;
    assert!(first.parts.expect("page count") > 1);
    let request = GetStateSnapshotRequest {
        snapshot_id: Some(first.snapshot_id.clone().expect("snapshot id")),
        part: Some(1),
        ..GetStateSnapshotRequest::default()
    };
    for other in ["agent.other-agent", "service.build-agent"] {
        let caller = connect(&server, other).await;
        let error = call_error::<_, GetStateSnapshotResponse>(&caller, target(other), &request).await;
        assert_eq!(error.code().code(), Code::FAILED_PRECONDITION);
        assert_eq!(error_info(&error).reason, "SNAPSHOT_EXPIRED");
    }

    let reconnected = connect(&server, owner).await;
    let next: GetStateSnapshotResponse = call(&reconnected, target(owner), &request).await;
    assert_eq!(next.part, Some(1));
    assert_eq!(next.snapshot_id, first.snapshot_id);
    assert_eq!(next.sha256, first.sha256);
    assert_eq!(next.host_revision, first.host_revision);
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn service_review_freshness_is_pinned_to_the_requested_snapshot_part() {
    let projection = FakeProjection {
        page_bytes: 17,
        ..FakeProjection::default()
    };
    let (server, _service_client, service) =
        start_service(Arc::new(FakeRex::default()), Arc::new(projection), block_grants(&[])).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let page: GetStateSnapshotResponse = call(
        &client,
        subject(principal, "", AdapterMethod::GetStateSnapshot),
        &GetStateSnapshotRequest {
            snapshot_id: Some("snapshot-1".to_owned()),
            part: Some(1),
            ..GetStateSnapshotRequest::default()
        },
    )
    .await;
    assert_eq!(page.part, Some(1));
    assert_eq!(page.payload.as_ref().expect("payload").len(), 17);
    let freshness = page.freshness.as_option().expect("freshness");
    assert_eq!(freshness.host_revision, page.host_revision);
    assert_eq!(freshness.state_epoch, page.state_epoch);
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn service_review_reassembles_pinned_pages_for_lists_and_session_grants() {
    let projection = FakeProjection {
        page_bytes: 17,
        ..FakeProjection::default()
    };
    let authorizer = Arc::new(DefaultAuthorizer::new(GrantSet::new(vec![grant(
        AdapterMethod::SendInput,
        SubjectTarget::Session(SessionKey::new(SESSION_KEY).expect("session")),
    )])));
    let (server, _service_client, service) =
        start_service(Arc::new(FakeRex::default()), Arc::new(projection), authorizer).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let sessions: ListSessionsResponse = call(
        &client,
        subject(principal, "", AdapterMethod::ListSessions),
        &ListSessionsRequest::default(),
    )
    .await;
    assert_eq!(sessions.sessions.len(), 1);
    let windows: ListWindowsResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::ListWindows),
        &ListWindowsRequest {
            session_id: Some(SESSION_ID.to_owned()),
            ..ListWindowsRequest::default()
        },
    )
    .await;
    assert_eq!(windows.windows.len(), 1);
    let blocks: ListBlocksResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::ListBlocks),
        &ListBlocksRequest {
            session_id: Some(SESSION_ID.to_owned()),
            ..ListBlocksRequest::default()
        },
    )
    .await;
    assert_eq!(blocks.blocks.len(), 1);
    for freshness in [&sessions.freshness, &windows.freshness, &blocks.freshness] {
        assert_eq!(freshness.as_option().expect("freshness").host_revision, Some(40));
    }
    let input: SendInputResponse = call(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::SendInput),
        &SendInputRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            text: Some("ok".to_owned()),
            ..SendInputRequest::default()
        },
    )
    .await;
    assert_eq!(input.bytes_written, Some(2));
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn round2_host_status_uses_the_recovered_identity_and_revision_together() {
    let projection = Arc::new(FakeProjection {
        identity: Some(ProjectionIdentity {
            host_id: "rex-host-2".to_owned(),
            rex_instance_id: "rex-instance-2".to_owned(),
            rex_version: "1.0.2".to_owned(),
            api_revision: 32,
            api_server_revision: 33,
        }),
        ..FakeProjection::default()
    });
    let (server, _service_client, service) =
        start_service(Arc::new(FakeRex::default()), projection.clone(), block_grants(&[])).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let status: GetHostStatusResponse = call(
        &client,
        subject(principal, "", AdapterMethod::GetHostStatus),
        &GetHostStatusRequest {
            context: buffa::MessageField::some(RequestContext {
                host_id: Some("rex-host-2".to_owned()),
                state_epoch: Some("epoch-1".to_owned()),
                ..RequestContext::default()
            }),
        },
    )
    .await;
    assert_eq!(status.host_id.as_deref(), Some("rex-host-2"));
    assert_eq!(status.rex_instance_id.as_deref(), Some("rex-instance-2"));
    assert_eq!(status.rex_version.as_deref(), Some("1.0.2"));
    assert_eq!(status.api_revision, Some(32));
    assert_eq!(status.api_server_revision, Some(33));
    assert_eq!(status.host_revision, Some(41));
    assert_eq!(projection.status_reads.load(Ordering::Relaxed), 1);
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn round2_asserted_epoch_must_match_the_snapshot_returned() {
    let projection = Arc::new(FakeProjection::default());
    // Admission sees a different epoch from the page supplied by the read.
    *projection.state_epoch.lock().expect("epoch") = StateEpoch::new("previous").expect("epoch");
    let (server, _service_client, service) =
        start_service(Arc::new(FakeRex::default()), projection, block_grants(&[])).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let context = buffa::MessageField::some(RequestContext {
        state_epoch: Some("previous".to_owned()),
        ..RequestContext::default()
    });
    let snapshot = call_error::<_, GetStateSnapshotResponse>(
        &client,
        subject(principal, "", AdapterMethod::GetStateSnapshot),
        &GetStateSnapshotRequest {
            context: context.clone(),
            ..GetStateSnapshotRequest::default()
        },
    )
    .await;
    let sessions = call_error::<_, ListSessionsResponse>(
        &client,
        subject(principal, "", AdapterMethod::ListSessions),
        &ListSessionsRequest {
            context: context.clone(),
        },
    )
    .await;
    let windows = call_error::<_, ListWindowsResponse>(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::ListWindows),
        &ListWindowsRequest {
            context: context.clone(),
            session_id: Some(SESSION_ID.to_owned()),
        },
    )
    .await;
    let blocks = call_error::<_, ListBlocksResponse>(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::ListBlocks),
        &ListBlocksRequest {
            context,
            session_id: Some(SESSION_ID.to_owned()),
            ..ListBlocksRequest::default()
        },
    )
    .await;
    for error in [snapshot, sessions, windows, blocks] {
        assert_eq!(error.code().code(), Code::FAILED_PRECONDITION);
        assert_eq!(error_info(&error).reason, "STATE_EPOCH_MISMATCH");
    }
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn round2_direct_rex_replies_do_not_claim_a_projection_cursor() {
    let projection = Arc::new(FakeProjection::default());
    let (server, _service_client, service) =
        start_service(Arc::new(FakeRex::default()), projection.clone(), block_grants(&[])).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let status: GetProgramStatusResponse = call(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::GetProgramStatus),
        &GetProgramStatusRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            ..GetProgramStatusRequest::default()
        },
    )
    .await;
    let opened: OpenSessionResponse = call(
        &client,
        subject(principal, "", AdapterMethod::OpenSession),
        &OpenSessionRequest::default(),
    )
    .await;
    assert!(status.freshness.as_option().is_none());
    assert!(opened.freshness.as_option().is_none());
    assert_eq!(
        projection.status_reads.load(Ordering::Relaxed),
        2,
        "one generation check per request"
    );
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn round2_program_status_preserves_optional_owner_and_timestamp() {
    let (server, _service_client, service) = start_service(
        Arc::new(FakeRex::default()),
        Arc::new(FakeProjection::default()),
        block_grants(&[]),
    )
    .await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let status: GetProgramStatusResponse = call(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::GetProgramStatus),
        &GetProgramStatusRequest {
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            ..GetProgramStatusRequest::default()
        },
    )
    .await;
    let owner = status.records[0].owner.as_option().expect("owner");
    assert_eq!(owner.pid, Some(123));
    assert_eq!(owner.name.as_deref(), Some("cargo"));
    let updated = status.records[0].updated_at.as_option().expect("timestamp");
    assert_eq!((updated.seconds, updated.nanos), (60, 123_000_000));
    assert!(status.records[1].owner.as_option().is_none());
    assert!(status.records[1].updated_at.as_option().is_none());
    service.stop().await.expect("stop");
}

fn keyed_creates() -> (OpenSessionRequest, OpenWindowRequest, OpenPaneRequest) {
    let key = Some("same".to_owned());
    let session_id = Some(SESSION_ID.to_owned());
    let layout = buffa::MessageField::some(LayoutNode {
        node: BlockSpec {
            flavor: Some("com.superlogical.terminal.shell".to_owned()),
            ..Default::default()
        }
        .into(),
    });
    (
        OpenSessionRequest {
            idempotency_key: key.clone(),
            ..Default::default()
        },
        OpenWindowRequest {
            session_id: session_id.clone(),
            layout: layout.clone(),
            idempotency_key: key.clone(),
            ..Default::default()
        },
        OpenPaneRequest {
            session_id,
            layout,
            direction: Some(SplitDirection::Vertical.into()),
            side: Some(SplitSide::After.into()),
            idempotency_key: key,
            ..Default::default()
        },
    )
}

#[tokio::test]
async fn legacy_create_keys_survive_omitting_absent_wire_options() {
    let rex = Arc::new(FakeRex::default());
    let (server, _connection, service) =
        start_service(rex.clone(), Arc::new(FakeProjection::default()), block_grants(&[])).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let (mut session, window, pane) = keyed_creates();
    let create = subject(principal, "", AdapterMethod::OpenSession);
    let _: OpenSessionResponse = call(&client, create.clone(), &session).await;
    let _: OpenWindowResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::OpenWindow),
        &window,
    )
    .await;
    let _: OpenPaneResponse = call(
        &client,
        subject(principal, &session_suffix(), AdapterMethod::OpenPane),
        &pane,
    )
    .await;
    let split = SplitSpec {
        direction: Some(SplitDirection::Vertical.into()),
        before: window.layout,
        after: pane.layout,
        ratio: None,
    };
    session.initial_windows.push(InitialWindow {
        display_name: None,
        layout: buffa::MessageField::some(LayoutNode { node: split.into() }),
    });
    let _: OpenSessionResponse = call(&client, create, &session).await;

    // Golden keys use the original sorted operation JSON, including nulls omitted on the wire.
    let block = serde_json::json!({"block": {"flavor": "com.superlogical.terminal.shell"}});
    let calls = rex.calls();
    assert_eq!(calls.len(), 4);
    assert_eq!(
        calls[0].payload,
        serde_json::json!({
            "initial_windows": [],
            "idempotency_key": "rex-nats:3d4bd8cec6acf3c58fe9477dd435f83c830a21d17f355b1121805d8a192c3a82"
        })
    );
    assert_eq!(
        calls[1].payload,
        serde_json::json!({
            "session_id": SESSION_ID, "layout": block, "focus": true,
            "idempotency_key": "rex-nats:4f70053d7c603ce60802d8ac6648bac6a147a8f1511c866424663cb6faf8fd87"
        })
    );
    assert_eq!(
        calls[2].payload,
        serde_json::json!({
            "session_id": SESSION_ID, "layout": block, "focus": false,
            "direction": "vertical", "side": "after",
            "idempotency_key": "rex-nats:61b110c0968e0f7cb1038d776ca241013ef475a3a4f903c6ee2f53f5b23ba0f2"
        })
    );
    assert_eq!(
        calls[3].payload,
        serde_json::json!({
            "initial_windows": [{"layout": {"split": {"direction": "vertical", "before": block, "after": block}}}],
            "idempotency_key": "rex-nats:a87f2922eb0793d2f8c3f74bd1810b0f8264d24f6923cb0f1b96170cc3ac8d08"
        })
    );
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn rex_contract_keyed_creates_omit_absent_options_and_never_retry_timeouts() {
    let rex = Arc::new(FakeRex {
        timeout_create: true,
        ..Default::default()
    });
    let (server, _connection, service) =
        start_service(rex.clone(), Arc::new(FakeProjection::default()), block_grants(&[])).await;
    for principal in ["agent.build-agent", "agent.other", "service.build-agent"] {
        let client = connect(&server, principal).await;
        let (session, window, pane) = keyed_creates();
        let session =
            call_error::<_, OpenSessionResponse>(&client, subject(principal, "", AdapterMethod::OpenSession), &session)
                .await;
        let window = call_error::<_, OpenWindowResponse>(
            &client,
            subject(principal, &session_suffix(), AdapterMethod::OpenWindow),
            &window,
        )
        .await;
        let pane = call_error::<_, OpenPaneResponse>(
            &client,
            subject(principal, &session_suffix(), AdapterMethod::OpenPane),
            &pane,
        )
        .await;
        for failure in [session, window, pane] {
            assert_eq!(failure.code().code(), Code::DEADLINE_EXCEEDED);
            assert_eq!(error_info(&failure).reason, "REX_TIMEOUT");
        }
    }
    let calls = rex.calls();
    assert_eq!(calls.len(), 9);
    let mut keys = std::collections::HashSet::new();
    for request in &calls {
        let payload = request.payload.as_object().expect("create payload");
        assert!(payload.values().all(|value| !value.is_null()), "omit absent options");
        let key = payload["idempotency_key"].as_str().expect("key");
        assert!(key.len() <= 128 && keys.insert(key));
    }
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn round2_create_keys_follow_the_operation_across_retries() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    let (server, _service_client, service) = start_service(rex.clone(), projection.clone(), block_grants(&[])).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Content-Type", ContentType::Protobuf.header_value());
    let mut keys = Vec::new();
    for (method, suffix, operation, key, changed) in [
        (
            AdapterMethod::OpenSession,
            String::new(),
            OpenSessionRequest {
                display_name: Some("work".to_owned()),
                ..Default::default()
            }
            .encode_to_vec(),
            OpenSessionRequest {
                idempotency_key: Some("retry".to_owned()),
                ..Default::default()
            }
            .encode_to_vec(),
            OpenSessionRequest {
                display_name: Some("other".to_owned()),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
        (
            AdapterMethod::OpenWindow,
            session_suffix(),
            OpenWindowRequest {
                session_id: Some(SESSION_ID.to_owned()),
                ..Default::default()
            }
            .encode_to_vec(),
            OpenWindowRequest {
                idempotency_key: Some("retry".to_owned()),
                ..Default::default()
            }
            .encode_to_vec(),
            OpenWindowRequest {
                session_id: Some(SESSION_ID.to_owned()),
                focus: Some(false),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
        (
            AdapterMethod::OpenPane,
            session_suffix(),
            OpenPaneRequest {
                session_id: Some(SESSION_ID.to_owned()),
                ..Default::default()
            }
            .encode_to_vec(),
            OpenPaneRequest {
                idempotency_key: Some("retry".to_owned()),
                ..Default::default()
            }
            .encode_to_vec(),
            OpenPaneRequest {
                session_id: Some(SESSION_ID.to_owned()),
                focus: Some(true),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
    ] {
        let target = subject(principal, &suffix, method);
        let first = [operation.as_slice(), &key].concat();
        // Protobuf unknown field 100, varint 1. The operation is unchanged.
        let reordered = [key.as_slice(), &[0xa0, 0x06, 0x01], &operation].concat();
        let other = [key.as_slice(), &changed].concat();
        for (epoch, encoded) in [("epoch-1", first), ("epoch-2", reordered), ("epoch-2", other)] {
            *projection.state_epoch.lock().expect("epoch") = StateEpoch::new(epoch).expect("epoch");
            // Field 1 carries RequestContext on all three create methods.
            let mut payload = ListSessionsRequest {
                context: buffa::MessageField::some(RequestContext {
                    state_epoch: Some(epoch.to_owned()),
                    ..Default::default()
                }),
            }
            .encode_to_vec();
            payload.extend(encoded);
            client
                .request_with_headers(target.clone(), headers.clone(), payload.into())
                .await
                .expect("reply");
            let calls = rex.calls();
            assert_eq!(calls.len(), keys.len() + 1);
            keys.push(
                calls.last().expect("call").payload["idempotency_key"]
                    .as_str()
                    .expect("key")
                    .to_owned(),
            );
        }
    }
    for group in keys.as_chunks::<3>().0 {
        assert_eq!(group[0], group[1]);
        assert_ne!(group[0], group[2]);
    }
    assert_ne!(keys[3], keys[6]);
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn round3_session_grant_preserves_epoch_mismatch_before_rex() {
    let rex = Arc::new(FakeRex::default());
    let projection = Arc::new(FakeProjection::default());
    *projection.state_epoch.lock().expect("epoch") = StateEpoch::new("previous").expect("epoch");
    let authorizer = Arc::new(DefaultAuthorizer::new(GrantSet::new(vec![grant(
        AdapterMethod::SendInput,
        SubjectTarget::Session(SessionKey::new(SESSION_KEY).expect("session")),
    )])));
    let (server, _connection, service) = start_service(rex.clone(), projection, authorizer).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let error = call_error::<_, SendInputResponse>(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::SendInput),
        &SendInputRequest {
            context: buffa::MessageField::some(RequestContext {
                state_epoch: Some("previous".to_owned()),
                ..RequestContext::default()
            }),
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            text: Some("ok".to_owned()),
            ..SendInputRequest::default()
        },
    )
    .await;
    assert_eq!(error.code().code(), Code::FAILED_PRECONDITION);
    assert_eq!(error_info(&error).reason, "STATE_EPOCH_MISMATCH");
    assert!(rex.calls().is_empty());
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn round3_asserted_epoch_cannot_target_replacement_connection() {
    let rex = Arc::new(FakeRex::default());
    rex.reconnects.store(1, Ordering::SeqCst);
    let (server, _connection, service) =
        start_service(rex.clone(), Arc::new(FakeProjection::default()), block_grants(&[])).await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let error = call_error::<_, OpenSessionResponse>(
        &client,
        subject(principal, "", AdapterMethod::OpenSession),
        &OpenSessionRequest {
            context: buffa::MessageField::some(RequestContext {
                state_epoch: Some("epoch-1".to_owned()),
                ..RequestContext::default()
            }),
            ..OpenSessionRequest::default()
        },
    )
    .await;
    assert_eq!(error.code().code(), Code::FAILED_PRECONDITION);
    assert_eq!(error_info(&error).reason, "STATE_EPOCH_MISMATCH");
    assert!(rex.calls().is_empty());
    service.stop().await.expect("stop");
}

#[tokio::test]
async fn round3_send_keys_stops_on_reconnect_after_first_key() {
    let rex = Arc::new(FakeRex {
        reconnect_after_key: true,
        ..FakeRex::default()
    });
    let (server, _connection, service) = start_service(
        rex.clone(),
        Arc::new(FakeProjection::default()),
        block_grants(&[AdapterMethod::SendKeys]),
    )
    .await;
    let principal = "agent.build-agent";
    let client = connect(&server, principal).await;
    let key = KeyStroke {
        key: Some(trogonai_proto::rex::v1::key_stroke::Key::Named(
            NamedKey::KEY_ENTER.into(),
        )),
        ..KeyStroke::default()
    };
    let error = call_error::<_, SendKeysResponse>(
        &client,
        subject(principal, &block_suffix(), AdapterMethod::SendKeys),
        &SendKeysRequest {
            context: buffa::MessageField::some(RequestContext {
                state_epoch: Some("epoch-1".to_owned()),
                ..RequestContext::default()
            }),
            session_id: Some(SESSION_ID.to_owned()),
            block_id: Some(BLOCK_ID.to_owned()),
            keys: vec![key.clone(), key],
            ..SendKeysRequest::default()
        },
    )
    .await;
    assert_eq!(error.code().code(), Code::FAILED_PRECONDITION);
    let info = error_info(&error);
    assert_eq!(info.reason, "STATE_EPOCH_MISMATCH");
    assert_eq!(info.metadata["key_index"], "1");
    assert_eq!(rex.calls().len(), 1);
    service.stop().await.expect("stop");
}
