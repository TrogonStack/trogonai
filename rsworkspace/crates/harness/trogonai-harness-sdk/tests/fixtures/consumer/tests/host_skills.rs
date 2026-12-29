use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai::provider::{
    EventStream, FinishReason, Message, ProviderCompletion, ProviderError, ProviderRequest, StreamEvent,
    StreamProvider, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai::skills::SkillLimits;
use trogonai::{CommandDisposition, ModelId, Prompt, RequestId, StopReason, System, TurnPresentationOutcome};
use trogonai_native::{LocalHost, LocalSkills};

static NEXT: AtomicUsize = AtomicUsize::new(0);

const WORKSPACE_PROOF: &str = "native-workspace-read-sentinel-91e2";
const HOST_SKILL_BODY: &str = "Apply host-supplied release verification steps.\n";
const OUTSIDE_SECRET: &str = "outside-skill-dir-secret-7a3b";
const WORKSPACE_UNTRUSTED_SECRET: &str = "untrusted-workspace-skill-secret-4c1f";

struct OwnedDir(PathBuf);

impl OwnedDir {
    fn new(prefix: &str) -> Self {
        let base = std::env::temp_dir().canonicalize().unwrap();
        let path = base.join(format!(
            "trogonai-sdk-consumer-skills-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for OwnedDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tool_call_stream(call: ToolCall) -> EventStream {
    Box::pin(futures_util::stream::iter(vec![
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
    ]))
}

fn final_text_stream(text: &str) -> EventStream {
    Box::pin(futures_util::stream::iter(vec![
        Ok(StreamEvent::Content(text.to_owned())),
        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: Some(text.to_owned()),
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        }))),
    ]))
}

fn tool_result_for<'a>(request: &'a ProviderRequest, call_id: &str) -> (&'a str, ToolStatus) {
    request
        .messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult {
                tool_call_id,
                content,
                status,
                ..
            } if tool_call_id.as_str() == call_id => Some((content.as_str(), *status)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected tool result for {call_id}"))
}

#[test]
fn native_local_host_with_explicit_skills_combines_wasm_file_roles_without_widening_fs_rights() {
    let workspace = OwnedDir::new("workspace");
    std::fs::write(workspace.0.join("proof.txt"), format!("{WORKSPACE_PROOF}\n")).unwrap();
    let untrusted_ws_skill = workspace.0.join(".trogonai-agent/skills/untrusted");
    std::fs::create_dir_all(&untrusted_ws_skill).unwrap();
    std::fs::write(
        untrusted_ws_skill.join("SKILL.md"),
        format!("---\nname: untrusted\ndescription: Must not load\n---\n\n{WORKSPACE_UNTRUSTED_SECRET}\n"),
    )
    .unwrap();

    let host_skills_root = OwnedDir::new("host-skills");
    let release_skill = host_skills_root.0.join("release");
    std::fs::create_dir(&release_skill).unwrap();
    std::fs::write(
        release_skill.join("SKILL.md"),
        format!("---\nname: release\ndescription: Host release check\n---\n\n{HOST_SKILL_BODY}"),
    )
    .unwrap();
    let outside_secret_file = host_skills_root.0.join("secret.txt");
    std::fs::write(&outside_secret_file, format!("{OUTSIDE_SECRET}\n")).unwrap();

    let catalog = LocalSkills::load_directory_strict(&host_skills_root.0, SkillLimits::default()).unwrap();

    struct NativeCombinedProvider {
        step: AtomicUsize,
        outside_path: PathBuf,
        requests: Mutex<Vec<ProviderRequest>>,
    }

    #[async_trait]
    impl StreamProvider for NativeCombinedProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            assert!(request.tools.iter().any(|tool| tool.name.as_str() == "read_file"));
            assert!(request.tools.iter().any(|tool| tool.name.as_str() == "skill"));
            assert!(
                !request
                    .tools
                    .iter()
                    .any(|tool| matches!(tool.name.as_str(), "write_file" | "edit_file" | "shell")),
                "read-only native profile with skills must not advertise shell or mutation tools"
            );
            self.requests.lock().unwrap().push(request.clone());
            match self.step.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(tool_call_stream(ToolCall::local(
                    ToolCallId::new("wasm-read").unwrap(),
                    ToolName::new("read_file").unwrap(),
                    r#"{"path":"proof.txt"}"#.to_owned(),
                ))),
                1 => {
                    let (content, status) = tool_result_for(&request, "wasm-read");
                    assert_eq!(status, ToolStatus::Success);
                    assert!(content.contains(WORKSPACE_PROOF));
                    Ok(tool_call_stream(ToolCall::local(
                        ToolCallId::new("host-skill").unwrap(),
                        ToolName::new("skill").unwrap(),
                        r#"{"name":"release","location":"host-skill:release"}"#.to_owned(),
                    )))
                }
                2 => {
                    let (content, status) = tool_result_for(&request, "host-skill");
                    assert_eq!(status, ToolStatus::Success);
                    assert!(content.contains(HOST_SKILL_BODY.trim()));
                    Ok(tool_call_stream(ToolCall::local(
                        ToolCallId::new("escape-fs-read").unwrap(),
                        ToolName::new("read_file").unwrap(),
                        serde_json::json!({ "path": self.outside_path.to_string_lossy() }).to_string(),
                    )))
                }
                3 => {
                    let (content, status) = tool_result_for(&request, "escape-fs-read");
                    assert!(
                        matches!(status, ToolStatus::Error | ToolStatus::Denied),
                        "exposing host skill directory must not grant read_file access to it"
                    );
                    assert!(!content.contains(OUTSIDE_SECRET));
                    Ok(tool_call_stream(ToolCall::local(
                        ToolCallId::new("untrusted-ws-skill").unwrap(),
                        ToolName::new("skill").unwrap(),
                        r#"{"name":"untrusted"}"#.to_owned(),
                    )))
                }
                4 => {
                    let (content, status) = tool_result_for(&request, "untrusted-ws-skill");
                    assert!(
                        matches!(status, ToolStatus::Error | ToolStatus::Denied),
                        "untrusted workspace skill must not be loadable"
                    );
                    assert!(!content.contains(WORKSPACE_UNTRUSTED_SECRET));
                    Ok(final_text_stream("native-skills-and-wasm-files-verified"))
                }
                _ => panic!("unexpected extra provider call"),
            }
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    let provider = Arc::new(NativeCombinedProvider {
        step: AtomicUsize::new(0),
        outside_path: outside_secret_file,
        requests: Mutex::new(Vec::new()),
    });
    let system = System::builder()
        .host(
            LocalHost::read_only(&workspace.0)
                .unwrap()
                .with_skills(catalog)
                .profile()
                .unwrap(),
        )
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();

    block_on(async {
        let session = system.open().await.unwrap();
        let outcome = session
            .start(Prompt::identified(
                RequestId::new("native-skill-turn-1").unwrap(),
                "Verify workspace read and host skill isolation",
            ))
            .await
            .unwrap()
            .finish()
            .await
            .unwrap();
        assert_eq!(outcome.receipt.disposition, CommandDisposition::Accepted);
        assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
        assert_eq!(outcome.stop_reason, StopReason::EndTurn);
        assert_eq!(outcome.text, "native-skills-and-wasm-files-verified");
    });
    assert_eq!(provider.step.load(Ordering::SeqCst), 5);
}
