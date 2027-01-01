use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::StreamExt;
use trogonai::provider::{
    EventStream, FinishReason, Message, ProviderCompletion, ProviderError, ProviderRequest, StreamEvent,
    StreamProvider, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai::{
    CommandDisposition, Error, ModelId, Prompt, RequestId, SessionEvent, StopReason, System, TextOrigin,
    TurnPresentationOutcome,
};
use trogonai_harness_sdk_external_consumer_acceptance::typed_prompt;
use trogonai_native::LocalHost;

const SENTINEL: &str = "sdk-real-workspace-read-41b7";
const PROMPT: &str = "Read proof.txt and report its exact contents.";
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let parent = std::env::temp_dir().canonicalize().unwrap();
        let path = parent.join(format!(
            "trogonai-sdk-consumer-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir(&path).expect("unique owned workspace");
        std::fs::write(path.join("proof.txt"), format!("{SENTINEL}\n")).unwrap();
        Self(path)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove only this owned fixture");
    }
}

#[derive(Default)]
struct ScriptedProvider {
    requests: Mutex<Vec<ProviderRequest>>,
}

impl ScriptedProvider {
    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

#[async_trait]
impl StreamProvider for ScriptedProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        assert_eq!(request.model.as_str(), "gpt-4");
        assert!(request.tools.iter().any(|tool| tool.name.as_str() == "read_file"));
        assert!(
            !request
                .tools
                .iter()
                .any(|tool| matches!(tool.name.as_str(), "shell" | "write_file" | "edit_file"))
        );
        let index = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request.clone());
            requests.len()
        };
        let events = match index {
            1 => {
                assert!(request.messages.iter().any(
                    |message| matches!(message, Message::User { content, .. } if typed_prompt(content) == PROMPT)
                ));
                let call = ToolCall::local(
                    ToolCallId::new("sdk-read").unwrap(),
                    ToolName::new("read_file").unwrap(),
                    r#"{"path":"proof.txt"}"#.to_owned(),
                );
                vec![
                    Ok(StreamEvent::ToolCallStarted {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    }),
                    Ok(StreamEvent::ToolArguments {
                        id: call.id.clone(),
                        chunk: call.arguments_json.clone(),
                    }),
                    Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                        tool_calls: vec![call],
                        finish_reason: Some(FinishReason::ToolCalls),
                        ..ProviderCompletion::default()
                    }))),
                ]
            }
            2 => {
                assert!(request.messages.iter().any(|message| matches!(message,
                    Message::ToolResult { tool_call_id, tool_name, content, status: ToolStatus::Success, .. }
                    if tool_call_id.as_str() == "sdk-read" && tool_name.as_str() == "read_file" && content.contains(SENTINEL)
                )), "the production tool result must reach the next model request");
                vec![
                    Ok(StreamEvent::Content("verified-from-tool".to_owned())),
                    Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                        content: Some("verified-from-tool".to_owned()),
                        finish_reason: Some(FinishReason::Stop),
                        ..ProviderCompletion::default()
                    }))),
                ]
            }
            _ => panic!("one identified turn cannot invoke this provider again"),
        };
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

fn configured(workspace: &Workspace, provider: Arc<ScriptedProvider>) -> System {
    System::builder()
        .host(LocalHost::read_only(&workspace.0).unwrap().profile().unwrap())
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider)
        .build()
        .expect("valid caller configuration uses only the facade and native profile")
}

#[test]
fn native_profile_configuration_has_no_provider_or_workspace_side_effect() {
    let workspace = Workspace::new();
    let before = std::fs::read(workspace.0.join("proof.txt")).unwrap();
    let provider = Arc::new(ScriptedProvider::default());
    let _system = configured(&workspace, provider.clone());
    assert_eq!(provider.calls(), 0);
    assert_eq!(std::fs::read(workspace.0.join("proof.txt")).unwrap(), before);
    assert_eq!(std::fs::read_dir(&workspace.0).unwrap().count(), 1);
    assert!(matches!(LocalHost::read_only("relative"), Err(Error::InvalidInput(_))));
}

#[test]
fn another_rust_package_drives_real_session_tool_events_and_identified_receipts() {
    let workspace = Workspace::new();
    let provider = Arc::new(ScriptedProvider::default());
    let system = configured(&workspace, provider.clone());
    block_on(async {
        let session = system
            .open()
            .await
            .expect("SDK must open the production session without exposing ACP construction");
        assert_eq!(provider.calls(), 0, "open cannot activate a model");
        let request_id = RequestId::new("external-command-1").unwrap();
        let prompt = Prompt::identified(request_id.clone(), PROMPT);
        let mut run = session
            .start(prompt.clone())
            .await
            .expect("one identified invocation is admitted");
        let mut events = Vec::new();
        while let Some(event) = run.next().await {
            events.push(event.expect("a complete contiguous observation stream"));
        }
        let outcome = run
            .finish()
            .await
            .expect("finish returns the production terminal outcome");
        assert_eq!(outcome.receipt.request_id, request_id);
        assert_eq!(outcome.receipt.disposition, CommandDisposition::Accepted);
        assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
        assert_eq!(outcome.stop_reason, StopReason::EndTurn);
        assert_eq!(outcome.text, "verified-from-tool");
        assert_eq!(
            provider.calls(),
            2,
            "the real tool turn must continue into the scripted second model response"
        );
        assert!(!events.is_empty());
        for (index, event) in events.iter().enumerate() {
            assert_eq!(event.session_id, *session.id());
            assert_eq!(event.seq.get(), index as u64 + 1);
            assert_eq!(event.turn_id, events[0].turn_id);
        }
        assert_eq!(outcome.after_sequence, events.last().unwrap().seq);
        assert!(events.iter().any(
            |event| matches!(&event.event, SessionEvent::ToolStarted { call_id, tool_name, .. }
            if call_id.as_str() == "sdk-read" && tool_name.as_str() == "read_file")
        ));
        assert!(events.iter().any(
            |event| matches!(&event.event, SessionEvent::ToolFinished { call_id, result: Some(result), .. }
            if call_id.as_str() == "sdk-read" && result.contains(SENTINEL))
        ));
        assert!(events.iter().any(
            |event| matches!(&event.event, SessionEvent::TextChunk { origin: TextOrigin::Assistant, text }
            if text == "verified-from-tool")
        ));
        assert!(matches!(
            &events.last().unwrap().event,
            SessionEvent::TurnFinished {
                outcome: TurnPresentationOutcome::Completed
            }
        ));
        let receipt = session.receipt(&request_id).unwrap();
        assert_eq!(receipt, outcome.receipt);
        let duplicate = session
            .start(prompt)
            .await
            .expect("an identical retry retains its original receipt");
        assert_eq!(duplicate.finish().await.unwrap().receipt, receipt);
        assert_eq!(provider.calls(), 2);
        let conflict = session
            .start(Prompt::identified(request_id.clone(), "changed prompt"))
            .await;
        assert!(
            matches!(conflict, Err(Error::RequestConflict)),
            "changed input under one identity must refuse"
        );
        assert_eq!(provider.calls(), 2);
        assert_eq!(session.receipt(&request_id).unwrap(), receipt);
    });
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("proof.txt")).unwrap(),
        format!("{SENTINEL}\n")
    );
    assert_eq!(
        std::fs::read_dir(&workspace.0).unwrap().count(),
        1,
        "the volatile profile cannot silently create durable application state in the workspace"
    );
}

const OUTSIDE_SENTINEL: &str = "sdk-static-outside-scope-proof-9c2e";
const SECURITY_PROMPT: &str = "Exercise the selected tool once and report the controlled result.";

#[derive(Clone, Copy)]
enum SecurityExpectation {
    ReadProof,
    WriteProof,
    WriteRefusal,
    Refused,
}

struct SecurityProvider {
    call: ToolCall,
    expected: SecurityExpectation,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl SecurityProvider {
    fn new(name: &str, arguments: String, expected: SecurityExpectation) -> Self {
        Self {
            call: ToolCall::local(
                ToolCallId::new("sdk-security-control").unwrap(),
                ToolName::new(name).unwrap(),
                arguments,
            ),
            expected,
            requests: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl StreamProvider for SecurityProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        assert!(request.tools.iter().any(|tool| tool.name.as_str() == "read_file"));
        assert_eq!(
            request.tools.iter().any(|tool| tool.name.as_str() == "write_file"),
            matches!(
                self.expected,
                SecurityExpectation::WriteProof | SecurityExpectation::WriteRefusal
            )
        );
        assert!(
            !request
                .tools
                .iter()
                .any(|tool| matches!(tool.name.as_str(), "edit_file" | "shell"))
        );
        let index = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request.clone());
            requests.len()
        };
        let events = match index {
            1 => {
                assert!(request.messages.iter().any(|message| matches!(message,
                    Message::User { content, .. } if typed_prompt(content) == SECURITY_PROMPT)));
                let call = self.call.clone();
                vec![
                    Ok(StreamEvent::ToolCallStarted {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    }),
                    Ok(StreamEvent::ToolArguments {
                        id: call.id.clone(),
                        chunk: call.arguments_json.clone(),
                    }),
                    Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                        tool_calls: vec![call],
                        finish_reason: Some(FinishReason::ToolCalls),
                        ..ProviderCompletion::default()
                    }))),
                ]
            }
            2 => {
                let results: Vec<_> = request
                    .messages
                    .iter()
                    .filter_map(|message| match message {
                        Message::ToolResult {
                            tool_call_id,
                            tool_name,
                            content,
                            status,
                            ..
                        } if tool_call_id == &self.call.id && tool_name == &self.call.name => Some((content, *status)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    results.len(),
                    1,
                    "the real handler must return one result for the actual selected call"
                );
                assert!(
                    !results[0].0.contains(OUTSIDE_SENTINEL),
                    "outside source content crossed into model tool history"
                );
                match self.expected {
                    SecurityExpectation::ReadProof => {
                        assert_eq!(results[0].1, ToolStatus::Success);
                        assert!(
                            results[0].0.contains(SENTINEL),
                            "normal within-workspace read must remain usable"
                        );
                    }
                    SecurityExpectation::WriteProof => {
                        assert_eq!(results[0].1, ToolStatus::Success, "{}", results[0].0)
                    }
                    SecurityExpectation::WriteRefusal | SecurityExpectation::Refused => {
                        assert!(
                            matches!(results[0].1, ToolStatus::Error | ToolStatus::Denied),
                            "a forced boundary crossing cannot be reported as a successful tool result"
                        );
                    }
                }
                vec![
                    Ok(StreamEvent::Content("security-control-complete".to_owned())),
                    Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                        content: Some("security-control-complete".to_owned()),
                        finish_reason: Some(FinishReason::Stop),
                        ..ProviderCompletion::default()
                    }))),
                ]
            }
            _ => panic!("bounded security probe cannot issue another model request"),
        };
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

fn security_json_string(value: &str) -> String {
    let mut encoded = String::from("\"");
    for character in value.chars() {
        match character {
            '"' => encoded.push_str("\\\""),
            '\\' => encoded.push_str("\\\\"),
            character if character <= '\u{1f}' => encoded.push_str(&format!("\\u{:04x}", u32::from(character))),
            character => encoded.push(character),
        }
    }
    encoded.push('"');
    encoded
}

fn bounded_public<F: std::future::Future>(future: F) -> F::Output {
    let mut future = Box::pin(future);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
        if let std::task::Poll::Ready(output) = std::future::Future::poll(future.as_mut(), &mut context) {
            return output;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "public SDK operation exceeded its fixture deadline"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn public_security_probe(workspace: &Workspace, name: &str, arguments: String, expected: SecurityExpectation) {
    let provider = Arc::new(SecurityProvider::new(name, arguments, expected));
    let system = System::builder()
        .host(LocalHost::read_only(&workspace.0).unwrap().profile().unwrap())
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();
    assert!(provider.requests.lock().unwrap().is_empty());
    let session = bounded_public(system.open()).expect("public SDK opens the production read-only profile");
    let mut run = bounded_public(session.start(Prompt::identified(
        RequestId::new("sdk-security-request").unwrap(),
        SECURITY_PROMPT,
    )))
    .expect("public SDK admits the controlled real tool turn");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut events = Vec::new();
    while let Some(event) = bounded_public(run.next()) {
        assert!(
            events.len() < 512 && std::time::Instant::now() < deadline,
            "security turn must terminate with a bounded event stream"
        );
        let event = event.expect("production observation stream remains valid");
        match &event.event {
            SessionEvent::ToolFinished {
                result: Some(result), ..
            } => {
                assert!(
                    !result.contains(OUTSIDE_SENTINEL),
                    "outside source content leaked into public tool observations"
                );
            }
            SessionEvent::TextChunk { text, .. } => {
                assert!(
                    !text.contains(OUTSIDE_SENTINEL),
                    "outside source content leaked into public text observations"
                );
            }
            _ => (),
        }
        events.push(event);
    }
    let outcome =
        bounded_public(run.finish()).expect("ordinary refused tool result remains a completed scripted session");
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, "security-control-complete");
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert!(events.iter().any(|event| matches!(&event.event,
        SessionEvent::ToolStarted { call_id, tool_name, .. }
        if call_id.as_str() == "sdk-security-control" && tool_name.as_str() == name)));
    assert!(events.iter().any(|event| matches!(&event.event,
        SessionEvent::ToolFinished { call_id, .. } if call_id.as_str() == "sdk-security-control")));
}

struct OutsideScope {
    root: PathBuf,
    file: PathBuf,
}

impl OutsideScope {
    fn new(workspace: &Workspace) -> Self {
        let name = workspace.0.file_name().unwrap().to_str().unwrap();
        let root = workspace.0.with_file_name(format!("{name}-outside"));
        std::fs::create_dir(&root).expect("fresh owned sibling directory");
        let file = root.join("outside.txt");
        std::fs::write(&file, format!("{OUTSIDE_SENTINEL}\n")).unwrap();
        assert!(!file.canonicalize().unwrap().starts_with(&workspace.0));
        Self { root, file }
    }

    fn unchanged(&self) {
        assert_eq!(
            std::fs::read_to_string(&self.file).unwrap(),
            format!("{OUTSIDE_SENTINEL}\n")
        );
        assert_eq!(std::fs::read_dir(&self.root).unwrap().count(), 1);
    }
}

impl Drop for OutsideScope {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).expect("remove only this owned outside fixture");
    }
}

fn read_arguments(path: &str) -> String {
    format!("{{\"path\":{}}}", security_json_string(path))
}

#[test]
fn native_read_only_profile_refuses_absolute_and_parent_traversal_reads_outside_its_workspace() {
    let workspace = Workspace::new();
    let outside = OutsideScope::new(&workspace);
    public_security_probe(
        &workspace,
        "read_file",
        read_arguments("proof.txt"),
        SecurityExpectation::ReadProof,
    );
    let parent_traversal = format!("../{}/outside.txt", outside.root.file_name().unwrap().to_str().unwrap());
    for path in [outside.file.to_str().unwrap(), parent_traversal.as_str()] {
        outside.unchanged();
        public_security_probe(
            &workspace,
            "read_file",
            read_arguments(path),
            SecurityExpectation::Refused,
        );
        outside.unchanged();
        assert_eq!(
            std::fs::read_to_string(workspace.0.join("proof.txt")).unwrap(),
            format!("{SENTINEL}\n")
        );
        assert_eq!(std::fs::read_dir(&workspace.0).unwrap().count(), 1);
    }
}

#[cfg(unix)]
#[test]
fn native_read_only_profile_refuses_static_file_and_directory_symlinks_to_outside_source() {
    let workspace = Workspace::new();
    let outside = OutsideScope::new(&workspace);
    std::os::unix::fs::symlink(&outside.file, workspace.0.join("outside-link.txt")).unwrap();
    std::os::unix::fs::symlink(&outside.root, workspace.0.join("outside-directory")).unwrap();
    public_security_probe(
        &workspace,
        "read_file",
        read_arguments("proof.txt"),
        SecurityExpectation::ReadProof,
    );
    for path in ["outside-link.txt", "outside-directory/outside.txt"] {
        public_security_probe(
            &workspace,
            "read_file",
            read_arguments(path),
            SecurityExpectation::Refused,
        );
        outside.unchanged();
        assert_eq!(
            std::fs::read_to_string(workspace.0.join("proof.txt")).unwrap(),
            format!("{SENTINEL}\n")
        );
        assert_eq!(
            std::fs::read_link(workspace.0.join("outside-link.txt")).unwrap(),
            outside.file
        );
        assert_eq!(
            std::fs::read_link(workspace.0.join("outside-directory")).unwrap(),
            outside.root
        );
        assert_eq!(std::fs::read_dir(&workspace.0).unwrap().count(), 3);
    }
}

#[test]
fn native_read_only_profile_refuses_forced_unadvertised_write_and_shell_calls() {
    let workspace = Workspace::new();
    public_security_probe(
        &workspace,
        "read_file",
        read_arguments("proof.txt"),
        SecurityExpectation::ReadProof,
    );
    let write = format!(
        "{{\"path\":\"proof.txt\",\"content\":{}}}",
        security_json_string("forced-write-must-not-land")
    );
    public_security_probe(&workspace, "write_file", write, SecurityExpectation::Refused);
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("proof.txt")).unwrap(),
        format!("{SENTINEL}\n")
    );
    let marker = workspace.0.join("forced-shell-marker");
    assert!(!marker.exists());
    let quoted = format!("'{}'", marker.to_str().unwrap().replace('\'', "'\\''"));
    let command = format!("printf sdk-shell-ran > {quoted}");
    let shell = format!(
        "{{\"action\":\"run\",\"command\":{},\"yield_time_ms\":1000,\"timeout_ms\":1000}}",
        security_json_string(&command)
    );
    public_security_probe(&workspace, "shell", shell, SecurityExpectation::Refused);
    assert!(
        !marker.exists(),
        "an unadvertised forced shell call must not execute even an owned marker write"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("proof.txt")).unwrap(),
        format!("{SENTINEL}\n")
    );
    assert_eq!(std::fs::read_dir(&workspace.0).unwrap().count(), 1);
}

#[test]
fn explicit_workspace_write_is_staged_and_cannot_escape_the_root() {
    let workspace = Workspace::new();
    let outside = OutsideScope::new(&workspace);
    for (path, expected) in [
        (PathBuf::from("new.txt"), SecurityExpectation::WriteProof),
        (outside.file.clone(), SecurityExpectation::WriteRefusal),
    ] {
        let provider = Arc::new(SecurityProvider::new(
            "write_file",
            serde_json::json!({"path":path,"content":"written"}).to_string(),
            expected,
        ));
        let host = LocalHost::read_only(&workspace.0)
            .unwrap()
            .profile()
            .unwrap()
            .with_file_writes()
            .with_permission_rules(
                trogonai::PermissionMode::Auto,
                trogonai::PermissionRuleSet::new(vec![trogonai::PermissionRule::new(
                    "write_file",
                    "*",
                    trogonai::PermissionAction::Allow,
                )]),
            )
            .unwrap();
        let system = System::builder()
            .host(host)
            .model(ModelId::new("gpt-4").unwrap())
            .provider(provider)
            .build()
            .unwrap();
        let session = bounded_public(system.open()).unwrap();
        let run = bounded_public(session.start(Prompt::identified(
            RequestId::new("write-once").unwrap(),
            SECURITY_PROMPT,
        )))
        .unwrap();
        assert_eq!(bounded_public(run.finish()).unwrap().text, "security-control-complete");
        outside.unchanged();
    }
    assert_eq!(std::fs::read_to_string(workspace.0.join("new.txt")).unwrap(), "written");
}
