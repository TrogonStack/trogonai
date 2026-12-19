use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::http::HeaderValue;
use trogonai_proto::rex::v1::key_stroke::Key;
use trogonai_proto::rex::v1::{KeyAction, KeyStroke, Modifiers, NamedKey};

use super::*;
use crate::rex_client::keys::lower_key_stroke;
use crate::subjects::AdapterMethod;

struct FakeServer {
    _directory: tempfile::TempDir,
    task: JoinHandle<()>,
}

impl FakeServer {
    async fn finish(self) {
        self.task.await.expect("fake Rex server");
    }
}

fn fake_listener<F, Fut>(handler: F) -> (RexEndpoint, FakeServer)
where
    F: FnOnce(UnixListener) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let directory = tempfile::tempdir().expect("tempdir");
    let socket_path = directory.path().join("rex.sock");
    let listener = UnixListener::bind(&socket_path).expect("bind fake Rex socket");
    let task = tokio::spawn(handler(listener));
    (
        RexEndpoint {
            socket_path,
            api_revision: 31,
            api_min_revision: 31,
        },
        FakeServer {
            _directory: directory,
            task,
        },
    )
}

#[allow(clippy::result_large_err)]
async fn accept_control(stream: UnixStream) -> WebSocketStream<UnixStream> {
    tokio_tungstenite::accept_hdr_async(stream, |request: &Request, mut response: Response| {
        assert_eq!(request.uri().path(), "/api/control");
        assert_eq!(
            request.headers().get("sec-websocket-protocol"),
            Some(&HeaderValue::from_static("rex.control.v1"))
        );
        response
            .headers_mut()
            .insert("sec-websocket-protocol", HeaderValue::from_static("rex.control.v1"));
        Ok(response)
    })
    .await
    .expect("WebSocket handshake")
}

async fn read_json(socket: &mut WebSocketStream<UnixStream>) -> Value {
    loop {
        match timeout(Duration::from_secs(3), socket.next())
            .await
            .expect("timed out waiting for Rex frame")
            .expect("Rex socket ended")
            .expect("Rex frame")
        {
            Message::Text(text) => return serde_json::from_str(text.as_str()).expect("Rex JSON"),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("unexpected Rex frame: {other:?}"),
        }
    }
}

async fn send_json(socket: &mut WebSocketStream<UnixStream>, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .expect("send Rex frame");
}

async fn send_welcome(socket: &mut WebSocketStream<UnixStream>, token: &str, resumed: bool) {
    send_json(
        socket,
        json!({
            "type": "welcome",
            "protocol": "rex.control.v1",
            "limits": {"max_message_bytes": 1_048_576},
            "client": {"id": "client:test", "reconnect_token": token, "resumed": resumed},
            "api_revision": 31,
            "api_server_revision": 31
        }),
    )
    .await;
}

async fn expect_bootstrap(socket: &mut WebSocketStream<UnixStream>) -> String {
    let request = read_json(socket).await;
    assert_eq!(request["type"], "request");
    assert_eq!(request["method"], "session.bootstrap");
    assert_eq!(request["payload"], json!({"event_scope": "all"}));
    request["id"].as_str().expect("request id").to_owned()
}

async fn send_bootstrap_response(socket: &mut WebSocketStream<UnixStream>, id: &str, seq: u64) {
    send_json(
        socket,
        json!({
            "type": "response",
            "id": id,
            "seq": seq,
            "payload": {
                "client_id": "client:test",
                "server_status": {"host_id": "host-a", "instance_id": "instance-a"},
                "attach_all": {"sessions": []},
                "selected_session": null
            }
        }),
    )
    .await;
}

async fn complete_handshake(socket: &mut WebSocketStream<UnixStream>, token: &str, resumed: bool) {
    let hello = read_json(socket).await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["api_revision"], 31);
    assert_eq!(hello["api_min_revision"], 31);
    send_welcome(socket, token, resumed).await;
    let id = expect_bootstrap(socket).await;
    send_bootstrap_response(socket, &id, 0).await;
}

fn request(method: &str, payload: Value) -> RexRequest {
    RexRequest {
        method: RexMethod::new(method).expect("method"),
        payload,
    }
}

#[test]
fn rex_method_accepts_known_shapes() {
    for method in [
        "server.status",
        "session.view",
        "session.new_split",
        "block.event",
        "com.superlogical.terminal.format",
    ] {
        assert_eq!(RexMethod::new(method).expect("method").as_str(), method);
    }
}

#[test]
fn rex_method_rejects_unsafe_shapes() {
    assert!(matches!(RexMethod::new(""), Err(RexMethodError::Empty)));
    assert!(matches!(
        RexMethod::new("Session.View"),
        Err(RexMethodError::InvalidCharacter('S'))
    ));
    assert!(matches!(RexMethod::new(".session"), Err(RexMethodError::Malformed)));
    assert!(matches!(
        RexMethod::new("session..view"),
        Err(RexMethodError::Malformed)
    ));
}

#[tokio::test]
async fn control_handshake_correlates_responses_and_merges_bootstrap_events() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut socket = accept_control(stream).await;
        let hello = read_json(&mut socket).await;
        assert_eq!(hello["type"], "hello");
        send_welcome(&mut socket, "token-1", false).await;
        let bootstrap = expect_bootstrap(&mut socket).await;
        send_json(
            &mut socket,
            json!({
                "type": "event",
                "seq": 5,
                "payload": {"type": "session_created", "payload": {"session_id": "session:old"}}
            }),
        )
        .await;
        send_json(
            &mut socket,
            json!({
                "type": "event",
                "seq": 6,
                "payload": {"type": "session_created", "payload": {"session_id": "session:new"}}
            }),
        )
        .await;
        send_bootstrap_response(&mut socket, &bootstrap, 5).await;

        let first = read_json(&mut socket).await;
        let second = read_json(&mut socket).await;
        assert_eq!(first["method"], "server.status");
        assert_eq!(second["method"], "server.version");

        for request in [&second, &first] {
            let method = request["method"].as_str().expect("method");
            send_json(
                &mut socket,
                json!({
                    "type": "response",
                    "id": request["id"],
                    "seq": 6,
                    "payload": {"method": method}
                }),
            )
            .await;
        }
    });

    let client = RexControlClient::new(endpoint);
    let mut events = client.subscribe_events().await.expect("event stream");
    let connection = client.connect().await.expect("connect");
    assert_eq!(connection.host_id, "host-a");
    assert_eq!(connection.rex_instance_id, "instance-a");
    assert_eq!(connection.api_revision, 31);

    let (status, version) = tokio::join!(
        client.call(request("server.status", json!({}))),
        client.call(request("server.version", json!({})))
    );
    assert_eq!(status.expect("status").payload, json!({"method": "server.status"}));
    assert_eq!(version.expect("version").payload, json!({"method": "server.version"}));

    let event = timeout(Duration::from_secs(2), events.next())
        .await
        .expect("event timeout")
        .expect("event stream ended")
        .expect("event");
    assert_eq!(event.seq, 6);
    assert_eq!(event.payload["type"], "session_created");
    assert_eq!(event.payload["payload"]["session_id"], "session:new");

    server.finish().await;
}

#[tokio::test]
async fn reconnect_signal_reestablishes_and_resets_event_sequence() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("first accept");
        let mut first = accept_control(stream).await;
        complete_handshake(&mut first, "token-1", false).await;
        drop(first);

        let (stream, _) = listener.accept().await.expect("second accept");
        let mut second = accept_control(stream).await;
        let hello = read_json(&mut second).await;
        assert_eq!(hello["reconnect_token"], "token-1");
        send_welcome(&mut second, "token-2", true).await;
        let bootstrap = expect_bootstrap(&mut second).await;
        send_bootstrap_response(&mut second, &bootstrap, 0).await;
        send_json(
            &mut second,
            json!({"type": "event", "seq": 1, "payload": {"type": "hosts_changed", "payload": {}}}),
        )
        .await;

        let status = read_json(&mut second).await;
        assert_eq!(status["method"], "server.status");
        send_json(
            &mut second,
            json!({"type": "response", "id": status["id"], "seq": 1, "payload": {"host_id": "host-a"}}),
        )
        .await;
    });

    let client = RexControlClient::new(endpoint);
    let mut reconnects = client.reconnect_signal();
    client.connect().await.expect("connect");

    let reconnect = timeout(Duration::from_secs(3), reconnects.next())
        .await
        .expect("reconnect timeout")
        .expect("reconnect stream ended");
    assert_eq!(reconnect.generation, 2);

    let mut events = client.subscribe_events().await.expect("event stream");
    let event = timeout(Duration::from_secs(2), events.next())
        .await
        .expect("event timeout")
        .expect("event stream ended")
        .expect("event");
    assert_eq!(event.seq, 1);

    let status = client
        .call(request("server.status", json!({})))
        .await
        .expect("status after reconnect");
    assert_eq!(status.seq, 1);
    assert_eq!(status.payload, json!({"host_id": "host-a"}));

    server.finish().await;
}

#[tokio::test]
async fn bootstrap_events_after_the_response_seq_precede_live_events() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut socket = accept_control(stream).await;
        let hello = read_json(&mut socket).await;
        assert_eq!(hello["type"], "hello");
        send_welcome(&mut socket, "token-1", false).await;
        let bootstrap = expect_bootstrap(&mut socket).await;

        // Rex queues this event after the bootstrap request starts but before
        // it writes the response, so its seq is above the response seq.
        send_json(
            &mut socket,
            json!({
                "type": "event",
                "seq": 6,
                "payload": {"type": "session_created", "payload": {"session_id": "session:queued"}}
            }),
        )
        .await;
        send_bootstrap_response(&mut socket, &bootstrap, 5).await;
        send_json(
            &mut socket,
            json!({
                "type": "event",
                "seq": 7,
                "payload": {"type": "session_created", "payload": {"session_id": "session:live"}}
            }),
        )
        .await;

        let status = read_json(&mut socket).await;
        assert_eq!(status["method"], "server.status");
        send_json(
            &mut socket,
            json!({"type": "response", "id": status["id"], "seq": 7, "payload": {"host_id": "host-a"}}),
        )
        .await;
    });

    let client = RexControlClient::new(endpoint);
    let mut events = client.subscribe_events().await.expect("event stream");
    client.connect().await.expect("connect");

    let queued = timeout(Duration::from_secs(2), events.next())
        .await
        .expect("queued event timeout")
        .expect("event stream ended")
        .expect("queued event");
    assert_eq!(queued.seq, 6);
    assert_eq!(queued.payload["payload"]["session_id"], "session:queued");

    let live = timeout(Duration::from_secs(2), events.next())
        .await
        .expect("live event timeout")
        .expect("event stream ended")
        .expect("live event");
    assert_eq!(live.seq, 7);
    assert_eq!(live.payload["payload"]["session_id"], "session:live");

    let status = client
        .call(request("server.status", json!({})))
        .await
        .expect("status after merged events");
    assert_eq!(status.payload, json!({"host_id": "host-a"}));

    server.finish().await;
}

#[tokio::test]
async fn non_idempotent_call_is_not_retried_after_disconnect() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("first accept");
        let mut first = accept_control(stream).await;
        complete_handshake(&mut first, "token-1", false).await;
        let write = read_json(&mut first).await;
        assert_eq!(write["method"], "com.superlogical.terminal.write");
        drop(first);

        let (stream, _) = listener.accept().await.expect("second accept");
        let mut second = accept_control(stream).await;
        let hello = read_json(&mut second).await;
        assert_eq!(hello["reconnect_token"], "token-1");
        send_welcome(&mut second, "token-2", false).await;
        let bootstrap = expect_bootstrap(&mut second).await;
        send_bootstrap_response(&mut second, &bootstrap, 0).await;

        let duplicate = timeout(Duration::from_millis(300), read_json(&mut second)).await;
        assert!(duplicate.is_err(), "the non-idempotent write was retried");
    });

    let client = RexControlClient::new(endpoint);
    client.connect().await.expect("connect");
    let error = client
        .call(request(
            "com.superlogical.terminal.write",
            json!({"session_id": "session:1", "block_id": "block:1", "args": {"data": "not logged"}}),
        ))
        .await;
    assert!(error.is_err());

    server.finish().await;
}

#[tokio::test]
async fn send_keys_calls_block_event_once_per_key_in_order() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut socket = accept_control(stream).await;
        complete_handshake(&mut socket, "token-1", false).await;

        for expected in ["enter", "key_c"] {
            let request = read_json(&mut socket).await;
            assert_eq!(request["method"], "block.event");
            assert_eq!(request["payload"]["session_id"], "session:1");
            assert_eq!(request["payload"]["block_id"], "block:1");
            assert_eq!(request["payload"]["event"]["type"], "key");
            assert_eq!(request["payload"]["event"]["payload"]["key"], expected);
            send_json(
                &mut socket,
                json!({"type": "response", "id": request["id"], "seq": 1, "payload": {}}),
            )
            .await;
        }
    });

    let client = RexControlClient::new(endpoint);
    client.connect().await.expect("connect");
    let keys = [
        plain(NamedKey::KEY_ENTER),
        character(
            "c",
            Modifiers {
                ctrl: Some(true),
                ..Default::default()
            },
        ),
    ];
    let accepted = client
        .send_keys("session:1", "block:1", &keys)
        .await
        .expect("send keys");
    assert_eq!(accepted, 2);

    server.finish().await;
}

#[test]
fn adapter_method_mapping_covers_all_eighteen_rpcs() {
    let mappings = adapter_method_mappings();
    assert_eq!(mappings.len(), AdapterMethod::ALL.len());
    for method in AdapterMethod::ALL {
        let matches: Vec<_> = mappings
            .iter()
            .filter(|mapping| mapping.adapter_method == method)
            .collect();
        assert_eq!(matches.len(), 1, "missing mapping for {method}");
        assert!(!matches[0].rex_methods.is_empty());
    }
    for mapping in mappings {
        for rex_method in mapping.rex_methods {
            assert!(RexMethod::new(rex_method.as_str()).is_ok(), "invalid {rex_method:?}");
        }
    }
}

#[derive(Debug, Deserialize)]
struct KeyFixture {
    keys: Vec<KeyFixtureEntry>,
}

#[derive(Debug, Deserialize)]
struct KeyFixtureEntry {
    id: String,
    request: Value,
}

fn plain(key: NamedKey) -> KeyStroke {
    KeyStroke {
        key: Some(Key::Named(key.into())),
        mods: buffa::MessageField::some(Modifiers::default()),
        action: Some(KeyAction::PRESS.into()),
    }
}

fn modified(key: NamedKey, mods: Modifiers) -> KeyStroke {
    KeyStroke {
        mods: buffa::MessageField::some(mods),
        ..plain(key)
    }
}

fn character(character: &str, mods: Modifiers) -> KeyStroke {
    KeyStroke {
        key: Some(Key::Character(character.to_owned())),
        mods: buffa::MessageField::some(mods),
        action: Some(KeyAction::PRESS.into()),
    }
}

fn stroke_for_fixture(id: &str) -> KeyStroke {
    match id {
        "enter" => plain(NamedKey::KEY_ENTER),
        "ctrl-c" => character(
            "c",
            Modifiers {
                ctrl: Some(true),
                ..Default::default()
            },
        ),
        "ctrl-d" => character(
            "d",
            Modifiers {
                ctrl: Some(true),
                ..Default::default()
            },
        ),
        "escape" => plain(NamedKey::KEY_ESCAPE),
        "tab" => plain(NamedKey::KEY_TAB),
        "backspace" => plain(NamedKey::KEY_BACKSPACE),
        "arrow-up" => plain(NamedKey::KEY_ARROW_UP),
        "arrow-down" => plain(NamedKey::KEY_ARROW_DOWN),
        "arrow-left" => plain(NamedKey::KEY_ARROW_LEFT),
        "arrow-right" => plain(NamedKey::KEY_ARROW_RIGHT),
        "home" => plain(NamedKey::KEY_HOME),
        "end" => plain(NamedKey::KEY_END),
        "page-up" => plain(NamedKey::KEY_PAGE_UP),
        "page-down" => plain(NamedKey::KEY_PAGE_DOWN),
        "f1" => plain(NamedKey::KEY_F1),
        "f2" => plain(NamedKey::KEY_F2),
        "f3" => plain(NamedKey::KEY_F3),
        "f4" => plain(NamedKey::KEY_F4),
        "f5" => plain(NamedKey::KEY_F5),
        "f6" => plain(NamedKey::KEY_F6),
        "f7" => plain(NamedKey::KEY_F7),
        "f8" => plain(NamedKey::KEY_F8),
        "f9" => plain(NamedKey::KEY_F9),
        "f10" => plain(NamedKey::KEY_F10),
        "f11" => plain(NamedKey::KEY_F11),
        "f12" => plain(NamedKey::KEY_F12),
        "alt-a" => character(
            "a",
            Modifiers {
                alt: Some(true),
                ..Default::default()
            },
        ),
        "shift-tab" => modified(
            NamedKey::KEY_TAB,
            Modifiers {
                shift: Some(true),
                ..Default::default()
            },
        ),
        _ => panic!("unknown fixture key {id}"),
    }
}

#[test]
fn every_key_fixture_entry_lowers_to_the_captured_rex_payload() {
    let fixture: KeyFixture =
        serde_json::from_str(include_str!("../../tests/fixtures/rex-key-fixture.json")).expect("key fixture");
    assert_eq!(fixture.keys.len(), 28);

    for entry in fixture.keys {
        let stroke = stroke_for_fixture(&entry.id);
        let payload = lower_key_stroke(&stroke).expect("lower key");
        assert_eq!(
            payload, entry.request["event"]["payload"],
            "payload mismatch for {}",
            entry.id
        );
        assert_eq!(
            lower_block_event(
                entry.request["session_id"].as_str().expect("session"),
                entry.request["block_id"].as_str().expect("block"),
                &stroke,
            )
            .expect("block event"),
            entry.request,
            "request mismatch for {}",
            entry.id
        );
    }
}

#[test]
fn key_lowering_rejects_unknown_or_ambiguous_keys() {
    let missing = KeyStroke::default();
    assert!(matches!(lower_key_stroke(&missing), Err(KeyLoweringError::MissingKey)));

    let unknown = KeyStroke {
        key: Some(Key::Named(NamedKey::NAMED_KEY_UNSPECIFIED.into())),
        ..KeyStroke::default()
    };
    assert!(matches!(
        lower_key_stroke(&unknown),
        Err(KeyLoweringError::UnknownNamedKey)
    ));

    for character in ["", "ab", "A", "é", "\n"] {
        let stroke = KeyStroke {
            key: Some(Key::Character(character.to_owned())),
            ..KeyStroke::default()
        };
        assert!(matches!(
            lower_key_stroke(&stroke),
            Err(KeyLoweringError::UnsupportedCharacter)
        ));
    }

    let no_action = KeyStroke {
        key: Some(Key::Named(NamedKey::KEY_ENTER.into())),
        action: Some(KeyAction::KEY_ACTION_UNSPECIFIED.into()),
        ..KeyStroke::default()
    };
    assert!(matches!(
        lower_key_stroke(&no_action),
        Err(KeyLoweringError::UnsupportedAction)
    ));
}

#[test]
fn key_lowering_sends_press_for_press_release() {
    let stroke = KeyStroke {
        key: Some(Key::Named(NamedKey::KEY_ENTER.into())),
        action: Some(KeyAction::PRESS_RELEASE.into()),
        ..KeyStroke::default()
    };
    let lowered = lower_key_stroke(&stroke).expect("press_release lowers");
    assert_eq!(lowered["action"], "press");
}

#[test]
fn pending_calls_hand_each_reply_to_its_response() {
    let mut pending = control::PendingCalls::default();
    let (reply, _receiver) = tokio::sync::oneshot::channel();
    pending.insert("call-1".to_owned(), reply);

    assert!(pending.take("call-2").is_none());
    assert!(pending.take("call-1").is_some());
    assert_eq!(pending.len(), 0);
}

#[test]
fn pending_calls_forget_calls_whose_caller_stopped_waiting() {
    let mut pending = control::PendingCalls::default();
    let (abandoned, receiver) = tokio::sync::oneshot::channel();
    pending.insert("timed-out".to_owned(), abandoned);
    drop(receiver);

    let (reply, _receiver) = tokio::sync::oneshot::channel();
    pending.insert("waiting".to_owned(), reply);

    assert_eq!(pending.len(), 1);
    assert!(pending.take("waiting").is_some());
}

#[tokio::test]
async fn review_bootstrap_deadline_survives_interleaved_events_and_pings() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut socket = accept_control(stream).await;
        let _ = read_json(&mut socket).await;
        send_welcome(&mut socket, "test", false).await;
        let bootstrap = expect_bootstrap(&mut socket).await;
        for seq in 1..=30 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let event = json!({"type":"event", "seq":seq, "payload":{}});
            if socket.send(Message::Ping(Default::default())).await.is_err()
                || socket.send(Message::Text(event.to_string().into())).await.is_err()
            {
                return;
            }
        }
        send_bootstrap_response(&mut socket, &bootstrap, 30).await;
    });
    let client = RexControlClient::new(endpoint).with_request_timeout(Duration::from_millis(250));
    assert_eq!(client.connect().await, Err(RexClientError::Timeout));
    server.finish().await;
}

#[tokio::test]
async fn review_bootstrap_rejects_more_events_than_can_be_replayed() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut socket = accept_control(stream).await;
        let _ = read_json(&mut socket).await;
        send_welcome(&mut socket, "test", false).await;
        let bootstrap = expect_bootstrap(&mut socket).await;
        for seq in 1..=constants::MAX_REPLAY_EVENTS + 1 {
            let event = json!({"type":"event", "seq":seq, "payload":{}});
            if socket.send(Message::Text(event.to_string().into())).await.is_err() {
                return;
            }
        }
        let response = json!({"type":"response", "id":bootstrap, "seq":0, "payload":{}});
        let _ = socket.send(Message::Text(response.to_string().into())).await;
    });
    let client = RexControlClient::new(endpoint);
    assert!(matches!(client.connect().await, Err(RexClientError::Connect(_))));
    server.finish().await;
}

#[tokio::test]
async fn review_stalled_control_write_forces_reconnect_without_replaying_the_request() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut stalled = accept_control(stream).await;
        complete_handshake(&mut stalled, "test", false).await;
        let (stream, _) = listener.accept().await.expect("reconnect");
        let mut resumed = accept_control(stream).await;
        complete_handshake(&mut resumed, "test", true).await;
        let status = read_json(&mut resumed).await;
        assert_eq!(status["method"], "server.status");
        send_json(
            &mut resumed,
            json!({"type":"response","id":status["id"],"seq":0,"payload":{}}),
        )
        .await;
    });
    let client = RexControlClient::new(endpoint).with_request_timeout(Duration::from_millis(500));
    let mut reconnects = client.reconnect_signal();
    client.connect().await.expect("connect");
    let write = request("block.event", json!({"data":"x".repeat(900 * 1024)}));
    assert!(matches!(
        client.call(write).await,
        Err(RexClientError::Timeout | RexClientError::Connect(_))
    ));
    let reconnect = timeout(Duration::from_secs(3), reconnects.next())
        .await
        .expect("writer should reconnect even when Rex never reads")
        .expect("reconnect");
    assert_eq!(reconnect.generation, 2);
    client
        .call(request("server.status", json!({})))
        .await
        .expect("new connection");
    server.finish().await;
}

#[tokio::test]
async fn review_bootstrap_gap_does_not_advance_the_event_baseline() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut socket = accept_control(stream).await;
        let _ = read_json(&mut socket).await;
        send_welcome(&mut socket, "test", false).await;
        let bootstrap = expect_bootstrap(&mut socket).await;
        send_json(&mut socket, json!({"type":"event", "seq":2, "payload":{}})).await;
        send_bootstrap_response(&mut socket, &bootstrap, 0).await;
    });
    let client = RexControlClient::new(endpoint);
    assert_eq!(
        client.connect().await,
        Err(RexClientError::EventSequence { expected: 1, actual: 2 }),
    );
    assert!(client.connection().is_none());
    server.finish().await;
}

#[tokio::test]
async fn review_reconnect_rejects_a_gap_before_announcing_the_new_generation() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("first accept");
        let mut first = accept_control(stream).await;
        complete_handshake(&mut first, "test", false).await;
        drop(first);
        let (stream, _) = listener.accept().await.expect("reconnect");
        let mut second = accept_control(stream).await;
        let _ = read_json(&mut second).await;
        send_welcome(&mut second, "test", true).await;
        let bootstrap = expect_bootstrap(&mut second).await;
        send_json(&mut second, json!({"type":"event","seq":2,"payload":{}})).await;
        send_bootstrap_response(&mut second, &bootstrap, 0).await;
        let (stream, _) = listener.accept().await.expect("retry");
        let mut third = accept_control(stream).await;
        complete_handshake(&mut third, "test", true).await;
    });
    let client = RexControlClient::new(endpoint);
    let mut events = client.subscribe_events().await.expect("event stream");
    let mut reconnects = client.reconnect_signal();
    client.connect().await.expect("connect");
    let dropped = timeout(Duration::from_secs(3), events.next())
        .await
        .expect("disconnect");
    assert!(matches!(dropped, Some(Err(RexClientError::Connect(_)))));
    let gap = timeout(Duration::from_secs(3), events.next()).await.expect("event gap");
    assert_eq!(gap, Some(Err(RexClientError::EventSequence { expected: 1, actual: 2 })));
    let reconnect = timeout(Duration::from_secs(3), reconnects.next())
        .await
        .expect("connected")
        .expect("reconnect");
    assert_eq!(reconnect.generation, 2);
    server.finish().await;
}

#[tokio::test]
async fn round2_bootstrap_requires_a_sequence_number() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut socket = accept_control(stream).await;
        let _ = read_json(&mut socket).await;
        send_welcome(&mut socket, "test", false).await;
        let id = expect_bootstrap(&mut socket).await;
        send_json(&mut socket, json!({"type":"response","id":id,"payload":{}})).await;
    });
    assert!(matches!(
        RexControlClient::new(endpoint).connect().await,
        Err(RexClientError::Protocol(_))
    ));
    server.finish().await;
}

#[tokio::test]
async fn round2_call_distinguishes_missing_seq_from_zero() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut socket = accept_control(stream).await;
        complete_handshake(&mut socket, "test", false).await;
        let call = read_json(&mut socket).await;
        send_json(
            &mut socket,
            json!({"type":"response","id":call["id"],"seq":0,"payload":{}}),
        )
        .await;
        let call = read_json(&mut socket).await;
        send_json(&mut socket, json!({"type":"response","id":call["id"],"payload":{}})).await;
    });
    let client = RexControlClient::new(endpoint);
    client.connect().await.expect("handshake");
    assert_eq!(
        client
            .call(request("server.status", json!({})))
            .await
            .expect("seq zero")
            .seq,
        0
    );
    assert!(matches!(
        client.call(request("server.status", json!({}))).await,
        Err(RexClientError::Protocol(_))
    ));
    server.finish().await;
}

#[tokio::test]
async fn round3_stale_generation_cannot_submit_on_the_reconnected_socket() {
    let (endpoint, server) = fake_listener(|listener| async move {
        let (stream, _) = listener.accept().await.expect("first accept");
        let mut first = accept_control(stream).await;
        complete_handshake(&mut first, "token-1", false).await;
        drop(first);

        let (stream, _) = listener.accept().await.expect("second accept");
        let mut second = accept_control(stream).await;
        complete_handshake(&mut second, "token-2", true).await;
        let next = read_json(&mut second).await;
        assert_eq!(next["method"], "server.status");
        send_json(
            &mut second,
            json!({"type": "response", "id": next["id"], "seq": 0, "payload": {}}),
        )
        .await;
    });
    let client = RexControlClient::new(endpoint);
    let mut reconnects = client.reconnect_signal();
    client.connect().await.expect("connect");
    let current = timeout(Duration::from_secs(3), reconnects.next())
        .await
        .expect("reconnect deadline")
        .expect("reconnect");
    assert_eq!(current.generation, 2);
    let stale = client.call_on_generation(1, request("session.create", json!({}))).await;
    assert_eq!(stale, Err(RexClientError::GenerationChanged));
    client
        .call_on_generation(current.generation, request("server.status", json!({})))
        .await
        .expect("current request");
    server.finish().await;
}
