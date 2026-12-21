//! Every capability this agent advertises, driven the way a client built on
//! the published ACP v1 schema would drive it.
//!
//! [`crate::schema_conformance_tests`] reads single frames. These tests hold
//! the two halves of a capability together: the request is written by the
//! upstream type, the real dispatcher and a real session arm answer it, and
//! the answer is read back by the upstream type. A capability `initialize`
//! advertises must answer, and one it leaves out must be refused, so the
//! advertisement and the dispatcher cannot drift apart unnoticed.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use agent_client_protocol_schema::ProtocolVersion as UpstreamProtocolVersion;
use agent_client_protocol_schema::v1 as upstream;
use async_trait::async_trait;
use futures_executor::block_on;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_mcp::contract::McpTransport;
use trogonai_harness_mcp::elicitation;
use trogonai_harness_permissions::prompt::PromptAnswer;
use trogonai_harness_tooling::{Mode, Modes, ReadOnlyTools};
use trogonai_harness_types::ModeId;

use crate::fixture::Collected;
use crate::jsonrpc::{Message, RequestId, error_code};
use crate::mcp_servers;
use crate::native_sessions::tests as native;
use crate::prompt::input::parse_prompt_input;
use crate::prompt::permission_option::PermissionOption;
use crate::prompt_seam::{PromptError, PromptHandler, PromptHandles, PromptRequest, TerminalOutcome};
use crate::schema_conformance_tests::lost_paths;
use crate::server::{ServerState, dispatch};
use crate::session_backend::SessionBackend;
use crate::wasm_sessions::WasmSessionBackend;
use crate::wasm_sessions::tests as wasm;
use crate::wire::StopReason;
use crate::wire::v1::requests::parse_permission_decision;
use crate::wire::{SessionMethods, parse_initialize_request};

const WORKSPACE: &str = "/work/project";

/// A turn that ends at once: these tests are about the session methods
/// around a prompt, not about what a model says.
struct EndsTheTurn;

#[async_trait(?Send)]
impl PromptHandler<OfflineTransport> for EndsTheTurn {
    async fn handle_prompt(
        &self,
        _handles: PromptHandles<OfflineTransport>,
        _request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        Ok(TerminalOutcome::StopReason(StopReason::EndTurn))
    }
}

/// A client on one connection, speaking through the real dispatcher.
struct Client {
    sink: Collected,
    state: ServerState<OfflineTransport>,
    backend: Rc<dyn SessionBackend<OfflineTransport>>,
    next_id: i64,
}

impl Client {
    /// A connection served by the native session arm, not yet initialized.
    fn native() -> Self {
        let sink = Collected::default();
        let state = native::rebinding_state(sink.clone(), Some(native::home()), Arc::new(native::two_workspaces()));
        Self {
            sink,
            state,
            backend: Rc::new(native::backend()),
            next_id: 0,
        }
        .uninitialized()
    }

    /// A connection served by the component session arm, not yet initialized.
    fn component() -> Self {
        let sink = Collected::default();
        let state = wasm::initialized_state(sink.clone());
        Self {
            sink,
            state,
            backend: Rc::new(WasmSessionBackend::new(wasm::MemoryStore::default())),
            next_id: 0,
        }
        .uninitialized()
    }

    /// Leaves the fixture's connection for `initialize` itself to set up,
    /// with the credential and workspace the real handler resolves.
    fn uninitialized(mut self) -> Self {
        let cfg = Rc::get_mut(&mut self.state.cfg).expect("the launch config is not yet shared");
        cfg.credential_override = Some("resolved-key".to_owned());
        cfg.workspace_root_override = Some(PathBuf::from(WORKSPACE));
        // A real `initialize` starts sessions under the profile's permission,
        // so the registry needs a mode for it beside one to switch to.
        let mode = |id: &str| ModeId::new(id).expect("valid mode id");
        cfg.mode_registry = Modes::new(
            mode("inspect"),
            ReadOnlyTools::none(),
            [
                Mode::new(mode("review"), "Review").confirming(PermissionMode::Ask),
                Mode::new(mode("inspect"), "Inspect").confirming(PermissionMode::Auto),
            ],
        );
        self.state.connection.borrow_mut().initialized = false;
        self
    }

    /// Sends `method` and returns the whole frame that answered it.
    fn call(&mut self, method: &str, params: &impl Serialize) -> Value {
        self.next_id += 1;
        let request = Message {
            id: Some(RequestId::Integer(self.next_id)),
            method: method.to_owned(),
            params: Some(serde_json::to_value(params).expect("the request serialises")),
            result: None,
            error: None,
        };
        let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(EndsTheTurn);
        block_on(dispatch(&mut self.state, &request, &self.backend, &handler)).expect("the answer reaches the client");
        self.sink
            .frames()
            .iter()
            .map(|frame| serde_json::from_str::<Value>(frame).expect("a JSON frame"))
            .find(|frame| frame.get("id").and_then(Value::as_i64) == Some(self.next_id))
            .expect("an answer to the request")
    }

    /// Sends `method` and reads its result as the upstream type `T`,
    /// refusing an error and anything `T` did not carry.
    fn ask<T: DeserializeOwned + Serialize>(&mut self, method: &str, params: &impl Serialize) -> T {
        let frame = self.call(method, params);
        assert!(frame.get("error").is_none(), "{method} was refused: {frame}");
        let result = frame["result"].to_string();
        assert_eq!(lost_paths::<T>(&result), Ok(Vec::new()), "{method} answered {result}");
        serde_json::from_str(&result).expect("upstream reads the result")
    }

    /// The error code `method` is refused with.
    fn refusal(&mut self, method: &str, params: &impl Serialize) -> i64 {
        let frame = self.call(method, params);
        frame["error"]["code"]
            .as_i64()
            .unwrap_or_else(|| panic!("{method} was not refused: {frame}"))
    }

    /// Initializes the connection as an upstream client and returns what the
    /// agent advertised.
    fn initialize(&mut self) -> upstream::AgentCapabilities {
        let answer: upstream::InitializeResponse = self.ask(
            "initialize",
            &upstream::InitializeRequest::new(UpstreamProtocolVersion::V1),
        );
        assert_eq!(answer.protocol_version, UpstreamProtocolVersion::V1);
        answer.agent_capabilities
    }

    /// Opens a session in the workspace and returns its id.
    fn new_session(&mut self) -> upstream::SessionId {
        let opened: upstream::NewSessionResponse =
            self.ask("session/new", &upstream::NewSessionRequest::new(WORKSPACE));
        opened.session_id
    }

    /// Every `session/update` sent so far must read whole as the upstream
    /// notification.
    fn assert_every_update_reads_whole(&self) {
        for frame in self.sink.frames() {
            let frame: Value = serde_json::from_str(&frame).expect("a JSON frame");
            if frame["method"] != "session/update" {
                continue;
            }
            assert_eq!(
                lost_paths::<upstream::SessionNotification>(&frame["params"].to_string()),
                Ok(Vec::new()),
                "{frame}"
            );
        }
    }
}

/// Whether each optional session method answers a request for `session_id`
/// rather than being refused as not found, in the order load, list, resume, status,
/// close. Close is asked last because it ends the session the others name.
fn session_methods_that_answer(client: &mut Client, session_id: &upstream::SessionId) -> [bool; 5] {
    let answers = |frame: Value| frame["error"]["code"] != error_code::METHOD_NOT_FOUND;
    [
        answers(client.call(
            "session/load",
            &upstream::LoadSessionRequest::new(session_id.clone(), WORKSPACE),
        )),
        answers(client.call("session/list", &upstream::ListSessionsRequest::new())),
        answers(client.call(
            "session/resume",
            &upstream::ResumeSessionRequest::new(session_id.clone(), WORKSPACE),
        )),
        answers(client.call(
            "session/status",
            &upstream::SessionStatusRequest::new(session_id.clone()),
        )),
        answers(client.call("session/close", &upstream::CloseSessionRequest::new(session_id.clone()))),
    ]
}

/// What `initialize` promised for the same methods, in the same order.
fn session_methods_advertised(capabilities: &upstream::AgentCapabilities) -> [bool; 5] {
    let session = &capabilities.session_capabilities;
    [
        capabilities.load_session,
        session.list.is_some(),
        session.resume.is_some(),
        session.status.is_some(),
        session.close.is_some(),
    ]
}

#[test]
fn the_native_arm_advertises_exactly_the_session_methods_it_answers() {
    let mut client = Client::native();
    let advertised = session_methods_advertised(&client.initialize());
    let session_id = client.new_session();

    assert_eq!(advertised, [true; 5]);
    assert_eq!(session_methods_that_answer(&mut client, &session_id), advertised);
}

#[test]
fn the_component_arm_advertises_exactly_the_session_methods_it_answers() {
    let mut client = Client::component();
    let advertised = session_methods_advertised(&client.initialize());
    let session_id = client.new_session();

    // This arm answers every optional session method, which is what lets
    // negotiation settle it on a revision that requires them.
    assert_eq!(advertised, [true; 5]);
    assert_eq!(session_methods_that_answer(&mut client, &session_id), advertised);
}

#[test]
fn the_capabilities_a_client_reads_are_the_documented_ones() {
    let capabilities = Client::native().initialize();

    // Advertised before any session exists, so it cannot follow one session's
    // model: an image block is always accepted and each turn decides how the
    // model is shown it. Both arms say the same.
    assert!(capabilities.prompt_capabilities.image);
    assert!(Client::component().initialize().prompt_capabilities.image);
    assert!(!capabilities.prompt_capabilities.audio);
    assert!(capabilities.prompt_capabilities.embedded_context);
    assert!(capabilities.mcp_capabilities.http);
    assert!(capabilities.mcp_capabilities.sse);
    // Not implemented, so not promised.
    let session = &capabilities.session_capabilities;
    assert_eq!(session.delete, None);
    assert_eq!(session.additional_directories, None);
    assert_eq!(session.system_prompt, None);
    assert_eq!(capabilities.auth.logout, None);
}

#[test]
fn a_stable_method_this_agent_does_not_advertise_is_refused_as_not_found() {
    let mut client = Client::native();
    client.initialize();
    let session_id = client.new_session();

    // `authMethods` is empty and neither `auth.logout` nor
    // `sessionCapabilities.delete` is advertised.
    for method in ["authenticate", "logout", "session/delete"] {
        assert_eq!(
            client.refusal(method, &json!({ "sessionId": session_id, "methodId": "none" })),
            error_code::METHOD_NOT_FOUND,
            "{method}"
        );
    }
}

#[test]
fn an_upstream_client_walks_a_native_session_through_its_whole_life() {
    let mut client = Client::native();
    client.initialize();
    let session_id = client.new_session();

    let listed: upstream::ListSessionsResponse = client.ask("session/list", &upstream::ListSessionsRequest::new());
    assert!(
        listed.sessions.is_empty(),
        "a session nothing was said in is not listed: {:?}",
        listed.sessions
    );

    let _: upstream::LoadSessionResponse = client.ask(
        "session/load",
        &upstream::LoadSessionRequest::new(session_id.clone(), WORKSPACE),
    );
    let _: upstream::ResumeSessionResponse = client.ask(
        "session/resume",
        &upstream::ResumeSessionRequest::new(session_id.clone(), WORKSPACE),
    );
    let _: upstream::SetSessionModeResponse = client.ask(
        "session/set_mode",
        &upstream::SetSessionModeRequest::new(session_id.clone(), "review"),
    );
    let configured: upstream::SetSessionConfigOptionResponse = client.ask(
        "session/set_config_option",
        &upstream::SetSessionConfigOptionRequest::new(session_id.clone(), "mode", "inspect"),
    );
    assert!(!configured.config_options.is_empty());
    let _: upstream::CloseSessionResponse =
        client.ask("session/close", &upstream::CloseSessionRequest::new(session_id));

    client.assert_every_update_reads_whole();
}

#[test]
fn session_status_distinguishes_the_component_session_from_its_saved_copy() {
    let mut client = Client::component();
    assert!(client.initialize().session_capabilities.status.is_some());
    let session_id = client.new_session();
    let status = upstream::SessionStatusRequest::new(session_id.clone());
    let open: upstream::SessionStatusResponse = client.ask("session/status", &status);
    assert_eq!(open.status, upstream::SessionStatus::Open);
    let _: upstream::CloseSessionResponse =
        client.ask("session/close", &upstream::CloseSessionRequest::new(session_id));
    let saved: upstream::SessionStatusResponse = client.ask("session/status", &status);
    assert_eq!(saved.status, upstream::SessionStatus::Saved);
    assert!(client.state.active_session_id().is_none());
    for params in [json!({}), json!({"sessionId":""}), json!({"sessionId":7})] {
        assert_eq!(client.refusal("session/status", &params), error_code::INVALID_PARAMS);
    }
}

#[test]
fn an_upstream_client_opens_lists_and_reloads_a_component_session() {
    let mut client = Client::component();
    client.initialize();
    let session_id = client.new_session();

    let listed: upstream::ListSessionsResponse = client.ask("session/list", &upstream::ListSessionsRequest::new());
    assert_eq!(listed.sessions.len(), 1);
    assert_eq!(listed.sessions[0].session_id, session_id);
    let _: upstream::LoadSessionResponse = client.ask(
        "session/load",
        &upstream::LoadSessionRequest::new(session_id, WORKSPACE),
    );

    client.assert_every_update_reads_whole();
}

#[test]
fn every_prompt_content_block_the_schema_defines_is_read_or_left_out_as_advertised() {
    let blocks = vec![
        upstream::ContentBlock::Text(upstream::TextContent::new("Explain this")),
        upstream::ContentBlock::ResourceLink(upstream::ResourceLink::new("plain.txt", "file:///work/plain.txt")),
        upstream::ContentBlock::Resource(upstream::EmbeddedResource::new(
            upstream::EmbeddedResourceResource::TextResourceContents(upstream::TextResourceContents::new(
                "embedded body",
                "file:///work/plain.txt",
            )),
        )),
        upstream::ContentBlock::Image(upstream::ImageContent::new("AQID", "image/png")),
        upstream::ContentBlock::Audio(upstream::AudioContent::new("AQID", "audio/wav")),
    ];
    let request =
        serde_json::to_value(upstream::PromptRequest::new("r-session", blocks)).expect("the request serialises");

    let parsed = block_on(parse_prompt_input(&native::two_workspaces(), Some(&request))).expect("the prompt is read");

    // Text and resource links are the baseline every agent must read; an
    // embedded resource and an image are advertised. Audio is advertised as
    // unsupported, so a block of it contributes nothing.
    assert_eq!(
        parsed.text,
        concat!(
            "Explain this\n",
            "File: file:///work/plain.txt\n",
            "File: file:///work/plain.txt\n",
            "embedded body\n",
            "[Image #1]",
        )
    );
    assert_eq!(parsed.pending_images.len(), 1);
    assert_eq!(parsed.pending_images[0].media_type, "image/png");
}

#[test]
fn every_mcp_transport_the_schema_defines_is_read_from_an_upstream_request() {
    let mut request = upstream::NewSessionRequest::new(WORKSPACE);
    request.mcp_servers = vec![
        upstream::McpServer::Http(upstream::McpServerHttp::new("streamable", "https://example.test/mcp")),
        upstream::McpServer::Sse(upstream::McpServerSse::new("legacy", "https://example.test/sse")),
        upstream::McpServer::Stdio(upstream::McpServerStdio::new("local", "/bin/server")),
    ];
    let params = serde_json::to_string(&request).expect("the request serialises");

    let servers = mcp_servers::parse(crate::wire::ProtocolVersion::V1, Some(&params)).expect("every server is read");

    let read: Vec<(&str, McpTransport)> = servers
        .iter()
        .map(|server| (server.name.as_str(), server.transport))
        .collect();
    assert_eq!(
        read,
        [
            ("streamable", McpTransport::Http),
            ("legacy", McpTransport::Sse),
            ("local", McpTransport::Stdio),
        ]
    );
}

#[test]
fn the_client_capabilities_an_upstream_client_declares_are_the_ones_read() {
    let declared = json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "fs": { "readTextFile": true, "writeTextFile": true },
            "terminal": true,
            "elicitation": { "form": {}, "url": {} },
        },
    });
    // Upstream carrying the document whole is what makes it the published
    // shape rather than this test's idea of it.
    assert_eq!(
        lost_paths::<upstream::InitializeRequest>(&declared.to_string()),
        Ok(Vec::new())
    );

    let read = parse_initialize_request(Some(&declared), false, SessionMethods::ALL).expect("the request is read");

    assert!(read.client_fs_read);
    assert!(read.client_fs_write);
    assert!(read.client_terminal);
    assert!(read.client_elicitation.form);
    assert!(read.client_elicitation.url);

    let silent = serde_json::to_value(upstream::InitializeRequest::new(UpstreamProtocolVersion::V1))
        .expect("the request serialises");
    let read = parse_initialize_request(Some(&silent), false, SessionMethods::ALL).expect("the request is read");
    assert!(!read.client_fs_read && !read.client_fs_write && !read.client_terminal);
    assert!(!read.client_elicitation.any());
}

#[test]
fn every_permission_answer_an_upstream_client_can_give_is_understood() {
    let selected = |option: PermissionOption| {
        upstream::RequestPermissionOutcome::Selected(upstream::SelectedPermissionOutcome::new(option.option_id()))
    };
    let answers = [
        (selected(PermissionOption::AllowOnce), PromptAnswer::Once),
        (selected(PermissionOption::AllowAlways), PromptAnswer::Always),
        (selected(PermissionOption::RejectOnce), PromptAnswer::Deny),
        (upstream::RequestPermissionOutcome::Cancelled, PromptAnswer::Deny),
    ];
    for (outcome, expected) in answers {
        let wire =
            serde_json::to_value(upstream::RequestPermissionResponse::new(outcome)).expect("the answer serialises");
        assert_eq!(parse_permission_decision(&wire), Some(expected), "{wire}");
    }
}

/// An MCP server's form question covering every field kind the projection
/// writes, as it arrives over modern MCP.
const FORM_QUESTION: &str = concat!(
    r#"{"message":"Profile","requestedSchema":{"type":"object","properties":{"#,
    r#""name":{"type":"string","title":"Name","minLength":1},"#,
    r#""age":{"type":"integer","minimum":0},"#,
    r#""subscribed":{"type":"boolean","default":true},"#,
    r#""colour":{"type":"string","enum":["red","blue"]},"#,
    r#""plan":{"type":"string","oneOf":[{"const":"a","title":"A"}]},"#,
    r#""tags":{"type":"array","items":{"type":"string","enum":["x","y"]}},"#,
    r#""mail":{"type":"string","format":"email"}"#,
    r#"},"required":["name"]}}"#,
);

fn projected_for_a_session(request: &elicitation::Request, url_id: Option<&str>) -> String {
    elicitation::project_to_acp_create_params(
        request,
        elicitation::AcpProjectionScope::Session {
            session_id: "r-session",
            tool_call_id: Some("q-call"),
        },
        url_id,
        None,
        &elicitation::Limits::default(),
    )
    .expect("the question projects onto ACP")
}

#[test]
fn upstream_carries_a_form_and_a_url_elicitation_and_its_completion_whole() {
    let limits = elicitation::Limits::default();
    let form =
        elicitation::parse_request(elicitation::Wire::ModernMcp, FORM_QUESTION, &limits).expect("a form question");
    assert_eq!(
        lost_paths::<upstream::CreateElicitationRequest>(&projected_for_a_session(&form, None)),
        Ok(Vec::new())
    );

    let url = elicitation::parse_request(
        elicitation::Wire::LegacyMcp202511,
        r#"{"mode":"url","message":"Authorize","url":"https://example.test/connect","elicitationId":"server-id"}"#,
        &limits,
    )
    .expect("a URL question");
    assert_eq!(
        lost_paths::<upstream::CreateElicitationRequest>(&projected_for_a_session(&url, Some("agent-id"))),
        Ok(Vec::new())
    );

    // The notification the responder sends once an accepted URL finishes.
    assert_eq!(
        lost_paths::<upstream::CompleteElicitationNotification>(&json!({ "elicitationId": "agent-id" }).to_string()),
        Ok(Vec::new())
    );
}

#[test]
fn every_elicitation_answer_an_upstream_client_can_give_is_understood() {
    let limits = elicitation::Limits::default();
    let form =
        elicitation::parse_request(elicitation::Wire::ModernMcp, FORM_QUESTION, &limits).expect("a form question");
    let asked = elicitation::parse_request(elicitation::Wire::Acp, &projected_for_a_session(&form, None), &limits)
        .expect("the projected question reads back");
    let accepted: upstream::CreateElicitationResponse = serde_json::from_value(json!({
        "action": "accept",
        "content": { "name": "Ada", "age": 36, "subscribed": true, "colour": "red", "tags": ["x"] },
    }))
    .expect("upstream reads an accepted form");
    let answers = [
        (accepted, elicitation::Action::Accept),
        (
            upstream::CreateElicitationResponse::new(upstream::ElicitationAction::Decline),
            elicitation::Action::Decline,
        ),
        (
            upstream::CreateElicitationResponse::new(upstream::ElicitationAction::Cancel),
            elicitation::Action::Cancel,
        ),
    ];
    for (answer, expected) in answers {
        let wire = serde_json::to_string(&answer).expect("the answer serialises");
        assert_eq!(
            elicitation::validate_response(&asked, &wire, &limits),
            Ok(expected),
            "{wire}"
        );
    }
}
