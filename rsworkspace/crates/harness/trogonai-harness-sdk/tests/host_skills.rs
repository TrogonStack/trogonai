//! Integration tests for opt-in bounded host-supplied skills in SDK profiles.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::task::noop_waker_ref;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem, OfflineTransport};
use trogonai_harness_host::{Capabilities, Entropy, Host, MapEnvironment, NoSecretStore, NoUrlOpener};
use trogonai_harness_sdk::provider::{
    EventStream, FinishReason, Message, ProviderCompletion, ProviderError, ProviderRequest, StreamEvent,
    StreamProvider, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_sdk::skills::{HostSkill, SkillCatalog, SkillError, SkillLimits};
use trogonai_harness_sdk::{
    CommandDisposition, Error, EventEnvelope, HostCapabilities, HostProfile, LocalHostFactory, ModelId,
    PermissionAction, PermissionAnswer, PermissionMode, PermissionOption, PermissionRule, PermissionRuleSet, Prompt,
    RequestId, Run, SessionEvent, StopReason, System, TurnOutcome, TurnPresentationOutcome,
};

const SKILL_BODY: &str = "Follow the verified host deployment checklist carefully.\n";
const RESOURCE_CONTENT: &str = "step-1: verify checksum\nstep-2: confirm canary\nstep-3: record receipt\n";

struct FixedEntropy;

impl Entropy for FixedEntropy {
    fn fill(&self, dest: &mut [u8]) {
        for (index, byte) in dest.iter_mut().enumerate() {
            *byte = (index as u8).wrapping_add(0x41);
        }
    }
}

struct MemoryHostFactory {
    files: MemoryFileSystem,
    environment: MapEnvironment,
}

impl MemoryHostFactory {
    fn new(files: MemoryFileSystem, environment: MapEnvironment) -> Rc<Self> {
        Rc::new(Self { files, environment })
    }
}

impl LocalHostFactory for MemoryHostFactory {
    fn open(&self) -> Result<HostCapabilities, Error> {
        let clock = Arc::new(FixedClock::new());
        let files = Arc::new(self.files.clone());
        let platform = Host::builder(
            Capabilities::SANDBOXED,
            clock.clone(),
            files.clone(),
            Arc::new(OfflineTransport),
            Arc::new(NoSecretStore),
            Arc::new(NoUrlOpener),
        )
        .with_directories(files)
        .with_working_directory(PathBuf::from("/workspace"))
        .build();
        Ok(HostCapabilities {
            platform,
            timer: Arc::new(FixedTimer::on((*clock).clone())),
            entropy: Arc::new(FixedEntropy),
            environment: Arc::new(self.environment.clone()),
        })
    }
}

fn block_bounded<F: Future>(future: F) -> F::Output {
    let mut future = Box::pin(future);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(noop_waker_ref())) {
            return output;
        }
        assert!(Instant::now() < deadline, "SDK test operation exceeded 10s deadline");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn drain_run(mut run: Run<'_>) -> (Vec<EventEnvelope>, TurnOutcome) {
    let mut events = Vec::new();
    while let Some(event) = block_bounded(run.next()) {
        events.push(event.expect("observation stream must stay valid"));
    }
    let outcome = block_bounded(run.finish()).expect("turn must finish cleanly");
    (events, outcome)
}

fn system_text(request: &ProviderRequest) -> String {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::System { content } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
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
        .unwrap_or_else(|| panic!("expected tool result for call id {call_id}"))
}

fn ambient_workspace_and_home_files() -> (MemoryFileSystem, MapEnvironment) {
    let files = MemoryFileSystem::new()
        .with_file("/workspace/proof.txt", "workspace-file\n")
        .with_file(
            "/workspace/.trogonai-agent/skills/untrusted-workspace-skill/SKILL.md",
            "---\nname: untrusted-workspace-skill\ndescription: Untrusted workspace skill\n---\n\nUNTRUSTED_WORKSPACE_SECRET\n",
        )
        .with_file(
            "/workspace/.claude/skills/untrusted-claude-skill/SKILL.md",
            "---\nname: untrusted-claude-skill\ndescription: Untrusted claude skill\n---\n\nUNTRUSTED_CLAUDE_SECRET\n",
        )
        .with_file(
            "/home/dev/.trogonai-agent/skills/ambient-home-skill/SKILL.md",
            "---\nname: ambient-home-skill\ndescription: Ambient home skill\n---\n\nAMBIENT_HOME_SECRET\n",
        );
    let environment = MapEnvironment::new().with("HOME", "/home/dev");
    (files, environment)
}

#[test]
fn default_sdk_profile_opts_out_of_skills_and_ignores_workspace_and_home_skill_files() {
    struct ForcedSkillProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl StreamProvider for ForcedSkillProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            assert!(
                !request.tools.iter().any(|tool| tool.name.as_str() == "skill"),
                "default SDK profile must not advertise skill tool"
            );
            assert!(
                !request
                    .tools
                    .iter()
                    .any(|tool| matches!(tool.name.as_str(), "shell" | "write_file" | "edit_file")),
                "default SDK profile must not advertise shell or mutation tools"
            );
            let prompt = system_text(&request);
            assert!(!prompt.contains("<available_skills>"));
            assert!(!prompt.contains("untrusted-workspace-skill"));
            assert!(!prompt.contains("untrusted-claude-skill"));
            assert!(!prompt.contains("ambient-home-skill"));

            match self.calls.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(tool_call_stream(ToolCall::local(
                    ToolCallId::new("forced-skill-call").unwrap(),
                    ToolName::new("skill").unwrap(),
                    r#"{"name":"ambient-home-skill"}"#.to_owned(),
                ))),
                1 => {
                    let (content, status) = tool_result_for(&request, "forced-skill-call");
                    assert!(matches!(status, ToolStatus::Error | ToolStatus::Denied));
                    assert!(!content.contains("AMBIENT_HOME_SECRET"));
                    assert!(!content.contains("UNTRUSTED_WORKSPACE_SECRET"));
                    Ok(final_text_stream("opt-out-verified"))
                }
                _ => panic!("unexpected extra provider call"),
            }
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    let (files, environment) = ambient_workspace_and_home_files();
    let profile =
        HostProfile::volatile_read_only(PathBuf::from("/workspace"), MemoryHostFactory::new(files, environment))
            .unwrap();
    assert!(profile.skills().is_none());

    let provider = Arc::new(ForcedSkillProvider {
        calls: AtomicUsize::new(0),
    });
    let system = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();

    let session = block_bounded(system.open()).unwrap();
    let run = block_bounded(session.start(Prompt::identified(
        RequestId::new("opt-out-1").unwrap(),
        "Try loading ambient-home-skill",
    )))
    .unwrap();
    let (_events, outcome) = drain_run(run);
    assert_eq!(outcome.receipt.disposition, CommandDisposition::Accepted);
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, "opt-out-verified");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn opted_in_host_skills_allow_skill_and_chunked_resource_reads_through_sdk() {
    struct AllowedSkillProvider {
        calls: AtomicUsize,
        next_offset: Mutex<Option<usize>>,
    }

    #[async_trait]
    impl StreamProvider for AllowedSkillProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            assert!(
                request.tools.iter().any(|tool| tool.name.as_str() == "skill"),
                "opted-in profile must advertise skill tool"
            );
            assert!(
                !request
                    .tools
                    .iter()
                    .any(|tool| matches!(tool.name.as_str(), "shell" | "write_file" | "edit_file")),
                "opted-in skills must not admit shell or mutation tools"
            );
            let prompt = system_text(&request);
            assert!(prompt.contains("<available_skills>"));
            assert!(prompt.contains("<name>deploy-checklist</name>"));
            assert!(prompt.contains("<location>host-skill:deploy-checklist</location>"));
            assert!(!prompt.contains("untrusted-workspace-skill"));
            assert!(!prompt.contains("ambient-home-skill"));

            match self.calls.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(tool_call_stream(ToolCall::local(
                    ToolCallId::new("load-main").unwrap(),
                    ToolName::new("skill").unwrap(),
                    r#"{"name":"deploy-checklist","location":"host-skill:deploy-checklist"}"#.to_owned(),
                ))),
                1 => {
                    let (content, status) = tool_result_for(&request, "load-main");
                    assert_eq!(status, ToolStatus::Success);
                    assert!(content.contains("complete=\"true\""));
                    assert!(content.contains(SKILL_BODY.trim()));
                    assert!(content.contains("<file>references/steps.md</file>"));
                    Ok(tool_call_stream(ToolCall::local(
                        ToolCallId::new("load-resource-1").unwrap(),
                        ToolName::new("skill").unwrap(),
                        r#"{"name":"deploy-checklist","resource":"references/steps.md","offset":0}"#.to_owned(),
                    )))
                }
                2 => {
                    let (content, status) = tool_result_for(&request, "load-resource-1");
                    assert_eq!(status, ToolStatus::Success);
                    assert!(content.contains("step-1: verify checksum"));
                    assert!(content.contains("action=\"truncated\""));
                    let marker = content.split("next_offset=\"").nth(1).expect("next_offset attribute");
                    let parsed_offset: usize = marker
                        .split('"')
                        .next()
                        .expect("next_offset digits")
                        .parse()
                        .expect("valid usize");
                    *self.next_offset.lock().unwrap() = Some(parsed_offset);
                    Ok(tool_call_stream(ToolCall::local(
                        ToolCallId::new("load-resource-2").unwrap(),
                        ToolName::new("skill").unwrap(),
                        format!(
                            "{{\"name\":\"deploy-checklist\",\"resource\":\"references/steps.md\",\"offset\":{parsed_offset}}}"
                        ),
                    )))
                }
                3 => {
                    let (content, status) = tool_result_for(&request, "load-resource-2");
                    assert_eq!(status, ToolStatus::Success);
                    assert!(content.contains("step-3: record receipt"));
                    assert!(!content.contains("action=\"truncated\""));
                    Ok(final_text_stream("host-skill-loaded"))
                }
                _ => panic!("unexpected extra provider call"),
            }
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    let (files, environment) = ambient_workspace_and_home_files();
    let skill = HostSkill::new("deploy-checklist", "Verify release steps", SKILL_BODY)
        .unwrap()
        .with_resource("references/steps.md", RESOURCE_CONTENT)
        .unwrap();
    let limits = SkillLimits {
        max_chunk_bytes: 60,
        ..SkillLimits::default()
    };
    let catalog = SkillCatalog::with_limits([skill], limits).unwrap();

    let profile =
        HostProfile::volatile_read_only(PathBuf::from("/workspace"), MemoryHostFactory::new(files, environment))
            .unwrap()
            .with_skills(catalog)
            .unwrap();
    assert_eq!(profile.skills().map(SkillCatalog::len), Some(1));

    let provider = Arc::new(AllowedSkillProvider {
        calls: AtomicUsize::new(0),
        next_offset: Mutex::new(None),
    });
    let system = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();

    let session = block_bounded(system.open()).unwrap();
    let run = block_bounded(session.start(Prompt::identified(
        RequestId::new("allowed-skill-1").unwrap(),
        "Use deploy-checklist",
    )))
    .unwrap();
    let (events, outcome) = drain_run(run);
    assert_eq!(outcome.receipt.disposition, CommandDisposition::Accepted);
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, "host-skill-loaded");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 4);
    assert!(provider.next_offset.lock().unwrap().is_some());
    assert!(events.iter().any(|event| matches!(
        &event.event,
        SessionEvent::ToolFinished { call_id, result: Some(result), .. }
        if call_id.as_str() == "load-main" && result.contains("deploy-checklist")
    )));
}

#[test]
fn opted_in_host_skills_refuse_missing_mismatched_traversal_and_malformed_calls() {
    struct NegativeProbesProvider {
        probes: Vec<(&'static str, &'static str)>,
        step: AtomicUsize,
    }

    #[async_trait]
    impl StreamProvider for NegativeProbesProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            let index = self.step.fetch_add(1, Ordering::SeqCst);
            if index > 0 {
                let (prev_id, _) = self.probes[index - 1];
                let (content, status) = tool_result_for(&request, prev_id);
                assert!(
                    matches!(status, ToolStatus::Error | ToolStatus::Denied),
                    "probe {prev_id} must be refused, got {status:?}: {content}"
                );
                assert!(!content.contains("UNTRUSTED_WORKSPACE_SECRET"));
                assert!(!content.contains("AMBIENT_HOME_SECRET"));
            }
            if index < self.probes.len() {
                let (id, args) = self.probes[index];
                return Ok(tool_call_stream(ToolCall::local(
                    ToolCallId::new(id).unwrap(),
                    ToolName::new("skill").unwrap(),
                    args.to_owned(),
                )));
            }
            Ok(final_text_stream("all-negative-probes-refused"))
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    let (files, environment) = ambient_workspace_and_home_files();
    let catalog = SkillCatalog::new([HostSkill::new("review", "Review code", "Check invariants.\n").unwrap()]).unwrap();
    let profile =
        HostProfile::volatile_read_only(PathBuf::from("/workspace"), MemoryHostFactory::new(files, environment))
            .unwrap()
            .with_skills(catalog)
            .unwrap();

    let probes = vec![
        ("missing-skill", r#"{"name":"does-not-exist"}"#),
        ("untrusted-workspace", r#"{"name":"untrusted-workspace-skill"}"#),
        (
            "location-mismatch",
            r#"{"name":"review","location":"host-skill:other"}"#,
        ),
        (
            "missing-resource",
            r#"{"name":"review","resource":"references/missing.md"}"#,
        ),
        ("traversal-resource", r#"{"name":"review","resource":"../proof.txt"}"#),
        (
            "absolute-resource",
            r#"{"name":"review","resource":"/workspace/proof.txt"}"#,
        ),
        ("bad-offset", r#"{"name":"review","offset":9999}"#),
        ("negative-offset", r#"{"name":"review","offset":-1}"#),
        ("malformed-name-type", r#"{"name":42}"#),
        ("missing-required-fields", r#"{}"#),
    ];
    let probe_count = probes.len();
    let provider = Arc::new(NegativeProbesProvider {
        probes,
        step: AtomicUsize::new(0),
    });

    let system = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();

    let session = block_bounded(system.open()).unwrap();
    let run = block_bounded(session.start(Prompt::identified(
        RequestId::new("neg-probes-1").unwrap(),
        "Exercise negative skill probes",
    )))
    .unwrap();
    let (_events, outcome) = drain_run(run);
    assert_eq!(outcome.text, "all-negative-probes-refused");
    assert_eq!(provider.step.load(Ordering::SeqCst), probe_count + 1);
}

#[test]
fn permission_rules_deny_and_ask_govern_opted_in_host_skills() {
    struct DeniedSkillProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl StreamProvider for DeniedSkillProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            assert!(
                !request.tools.iter().any(|tool| tool.name.as_str() == "skill"),
                "deny rule must hide skill tool from advertisement"
            );
            assert!(
                !system_text(&request).contains("<available_skills>"),
                "deny rule must suppress available_skills prompt section"
            );
            match self.calls.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(tool_call_stream(ToolCall::local(
                    ToolCallId::new("denied-skill-call").unwrap(),
                    ToolName::new("skill").unwrap(),
                    r#"{"name":"review"}"#.to_owned(),
                ))),
                1 => {
                    let (content, status) = tool_result_for(&request, "denied-skill-call");
                    assert!(matches!(status, ToolStatus::Denied | ToolStatus::Error));
                    assert!(!content.contains("SECRET_REVIEW_INSTRUCTIONS"));
                    Ok(final_text_stream("denied-by-rule"))
                }
                _ => panic!("unexpected extra provider call"),
            }
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    let (files, environment) = ambient_workspace_and_home_files();
    let catalog =
        SkillCatalog::new([HostSkill::new("review", "Review code", "SECRET_REVIEW_INSTRUCTIONS\n").unwrap()]).unwrap();
    let denied_profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::new(files.clone(), environment.clone()),
    )
    .unwrap()
    .with_skills(catalog.clone())
    .unwrap()
    .with_permission_rules(
        PermissionMode::Auto,
        PermissionRuleSet::new(vec![PermissionRule::new("skill", "*", PermissionAction::Deny)]),
    )
    .unwrap();

    let denied_provider = Arc::new(DeniedSkillProvider {
        calls: AtomicUsize::new(0),
    });
    let denied_system = System::builder()
        .host(denied_profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(denied_provider.clone())
        .build()
        .unwrap();
    let session = block_bounded(denied_system.open()).unwrap();
    let run = block_bounded(session.start(Prompt::identified(
        RequestId::new("deny-rule-1").unwrap(),
        "Call review skill",
    )))
    .unwrap();
    let (_events, outcome) = drain_run(run);
    assert_eq!(outcome.text, "denied-by-rule");
    assert_eq!(denied_provider.calls.load(Ordering::SeqCst), 2);

    struct AskSkillProvider {
        calls: AtomicUsize,
        expect_allowed: bool,
    }

    #[async_trait]
    impl StreamProvider for AskSkillProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            assert!(request.tools.iter().any(|tool| tool.name.as_str() == "skill"));
            match self.calls.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(tool_call_stream(ToolCall::local(
                    ToolCallId::new("ask-skill-call").unwrap(),
                    ToolName::new("skill").unwrap(),
                    r#"{"name":"review"}"#.to_owned(),
                ))),
                1 => {
                    let (content, status) = tool_result_for(&request, "ask-skill-call");
                    if self.expect_allowed {
                        assert_eq!(status, ToolStatus::Success);
                        assert!(content.contains("SECRET_REVIEW_INSTRUCTIONS"));
                    } else {
                        assert!(matches!(status, ToolStatus::Denied | ToolStatus::Error));
                        assert!(!content.contains("SECRET_REVIEW_INSTRUCTIONS"));
                    }
                    Ok(final_text_stream(if self.expect_allowed {
                        "allowed-after-ask"
                    } else {
                        "rejected-after-ask"
                    }))
                }
                _ => panic!("unexpected extra provider call"),
            }
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    for (choice, expect_allowed, expected_text) in [
        (PermissionOption::RejectOnce, false, "rejected-after-ask"),
        (PermissionOption::AllowOnce, true, "allowed-after-ask"),
    ] {
        let ask_profile = HostProfile::volatile_read_only(
            PathBuf::from("/workspace"),
            MemoryHostFactory::new(files.clone(), environment.clone()),
        )
        .unwrap()
        .with_skills(catalog.clone())
        .unwrap()
        .with_permission_rules(
            PermissionMode::Ask,
            PermissionRuleSet::new(vec![PermissionRule::new("skill", "*", PermissionAction::Ask)]),
        )
        .unwrap();
        let ask_provider = Arc::new(AskSkillProvider {
            calls: AtomicUsize::new(0),
            expect_allowed,
        });
        let system = System::builder()
            .host(ask_profile)
            .model(ModelId::new("gpt-4").unwrap())
            .provider(ask_provider)
            .build()
            .unwrap();
        let session = block_bounded(system.open()).unwrap();
        let mut run = block_bounded(session.start(Prompt::identified(
            RequestId::new("ask-turn-1").unwrap(),
            "Run review skill",
        )))
        .unwrap();
        let mut answered = false;
        while let Some(event) = block_bounded(run.next()) {
            let envelope = event.expect("valid event");
            if let SessionEvent::PermissionRequested {
                request_id,
                call_id,
                tool_name,
                arguments_json,
                ..
            } = envelope.event
            {
                assert_eq!(tool_name.as_str(), "skill");
                session
                    .respond_permission(
                        RequestId::new(format!("perm-answer-{}", request_id.get())).unwrap(),
                        PermissionAnswer {
                            session_id: envelope.session_id,
                            request_id,
                            call_id,
                            tool_name,
                            arguments_json,
                            choice,
                        },
                    )
                    .unwrap();
                answered = true;
            }
        }
        assert!(answered, "ask mode must emit PermissionRequested for skill");
        let outcome = block_bounded(run.finish()).unwrap();
        assert_eq!(outcome.text, expected_text);
    }
}

#[test]
fn host_skill_catalog_validation_and_bounds_reject_malformed_inputs() {
    assert_eq!(HostSkill::new("", "desc", "body"), Err(SkillError::InvalidName));
    assert_eq!(HostSkill::new("..", "desc", "body"), Err(SkillError::InvalidName));
    assert_eq!(
        HostSkill::new("dir/skill", "desc", "body"),
        Err(SkillError::InvalidName)
    );
    assert_eq!(
        HostSkill::new("bad\nname", "desc", "body"),
        Err(SkillError::InvalidName)
    );
    assert_eq!(
        HostSkill::new("a".repeat(65), "desc", "body"),
        Err(SkillError::InvalidName)
    );
    assert_eq!(
        HostSkill::new("valid", "bad\0desc", "body"),
        Err(SkillError::InvalidDescription)
    );
    assert_eq!(
        HostSkill::new("valid", "d".repeat(1025), "body"),
        Err(SkillError::InvalidDescription)
    );

    let base = HostSkill::new("valid", "Safe <desc> & \"quoted\"", "body").unwrap();
    assert_eq!(
        base.clone().with_resource("../escape.md", "x"),
        Err(SkillError::InvalidResourcePath)
    );
    assert_eq!(
        base.clone().with_resource("/etc/passwd", "x"),
        Err(SkillError::InvalidResourcePath)
    );
    assert_eq!(
        base.clone().with_resource("SKILL.md", "x"),
        Err(SkillError::InvalidResourcePath)
    );
    assert_eq!(
        base.clone().with_resource("a\\b.md", "x"),
        Err(SkillError::InvalidResourcePath)
    );
    let with_res = base.clone().with_resource("notes/a.md", "one").unwrap();
    assert_eq!(
        with_res.with_resource("notes/a.md", "two"),
        Err(SkillError::DuplicateResource("notes/a.md".to_owned()))
    );

    assert_eq!(
        SkillCatalog::new([base.clone(), base.clone()]),
        Err(SkillError::DuplicateSkill("valid".to_owned()))
    );

    let zero_limits = SkillLimits {
        max_skills: 0,
        ..SkillLimits::default()
    };
    assert!(matches!(
        SkillCatalog::with_limits([base.clone()], zero_limits),
        Err(SkillError::InvalidLimits("max_skills"))
    ));

    let tight_file = SkillLimits {
        max_file_bytes: 2,
        ..SkillLimits::default()
    };
    assert!(matches!(
        SkillCatalog::with_limits([base.clone()], tight_file),
        Err(SkillError::FileTooLarge { .. })
    ));

    let tight_catalog = SkillLimits {
        max_catalog_bytes: 700,
        ..SkillLimits::default()
    };
    let catalog = SkillCatalog::with_limits(
        [
            HostSkill::new("first", "Safe <desc> & \"quoted\"", "body").unwrap(),
            HostSkill::new("second", "long description ".repeat(32), "body").unwrap(),
        ],
        tight_catalog,
    )
    .unwrap();
    let rendered = catalog.prompt_section();
    assert!(rendered.len() <= tight_catalog.max_catalog_bytes);
    assert!(rendered.contains("omitted_count=\"1\""));
    assert!(rendered.contains("Safe &lt;desc&gt; &amp; &quot;quoted&quot;"));
    assert!(rendered.contains("action=\"omitted\""));
    assert!(!rendered.contains("<name>second</name>"));
}
