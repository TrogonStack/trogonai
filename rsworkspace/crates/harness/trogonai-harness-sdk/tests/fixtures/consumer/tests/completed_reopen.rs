//! Completed-session reopen over the real native SDK in fresh processes.

#[path = "support/queued_intake.rs"]
mod intake;
use intake::*;

#[test]
#[ignore = "owned child selected by the public native persistence tests"]
fn completed_session_child() {
    completed_session_child_main();
}

#[test]
fn native_completed_state_reopens_in_a_fresh_process_without_old_tool_or_provider_work() {
    let fixture = Fixture::new();
    let id = fixture.create();
    let original = snapshot(&fixture.state());
    std::fs::remove_file(fixture.workspace().join("proof.txt")).unwrap();
    child(
        &fixture,
        "reopen",
        Some(&id),
        &fixture.state(),
        &fixture.workspace(),
    );
    assert_eq!(
        snapshot(&fixture.state()),
        original,
        "load alone must preserve canonical bytes"
    );
    child(
        &fixture,
        "continue",
        Some(&id),
        &fixture.state(),
        &fixture.workspace(),
    );
    assert!(!fixture.workspace().join("proof.txt").exists());
}

#[test]
fn unknown_session_and_a_different_explicit_state_root_refuse_without_activation() {
    let fixture = Fixture::new();
    let id = fixture.create();
    let original = snapshot(&fixture.state());
    let missing = SessionId::new("unknown-completed-session").unwrap();
    child(
        &fixture,
        "missing",
        Some(&missing),
        &fixture.state(),
        &fixture.workspace(),
    );
    assert_eq!(snapshot(&fixture.state()), original);
    child(
        &fixture,
        "missing",
        Some(&id),
        &fixture.0.join("wrong-state"),
        &fixture.workspace(),
    );
    assert!(snapshot(&fixture.0.join("wrong-state")).is_empty());
    assert_eq!(snapshot(&fixture.state()), original);
}

#[test]
fn malformed_authentic_canonical_manifest_refuses_without_repair_or_provider_work() {
    let fixture = Fixture::new();
    let id = fixture.create();
    let copied = fixture.0.join("corrupt-state");
    copy_tree(&fixture.state(), &copied);
    std::fs::write(copied.join(id.as_str()).join("session.json"), [0xff]).unwrap();
    let malformed = snapshot(&copied);
    child(
        &fixture,
        "invalid",
        Some(&id),
        &copied,
        &fixture.workspace(),
    );
    assert_eq!(snapshot(&copied), malformed);
}

#[test]
fn authentic_state_copied_under_another_session_identity_cannot_open_as_that_identity() {
    let fixture = Fixture::new();
    let id = fixture.create();
    let alias = SessionId::new("different-completed-identity").unwrap();
    copy_tree(
        &fixture.state().join(id.as_str()),
        &fixture.state().join(alias.as_str()),
    );
    let counterfeit = snapshot(&fixture.state());
    child(
        &fixture,
        "invalid",
        Some(&alias),
        &fixture.state(),
        &fixture.workspace(),
    );
    assert_eq!(snapshot(&fixture.state()), counterfeit);
}

#[test]
fn persisted_workspace_identity_cannot_broaden_a_new_native_read_only_admission() {
    let fixture = Fixture::new();
    let id = fixture.create();
    let other = fixture.0.join("other-workspace");
    private_directory(&other);
    std::fs::write(other.join("proof.txt"), "other-workspace-must-not-be-read").unwrap();
    let original = snapshot(&fixture.state());
    let other_before = snapshot(&other);
    child(&fixture, "workspace", Some(&id), &fixture.state(), &other);
    assert_eq!(snapshot(&fixture.state()), original);
    assert_eq!(snapshot(&other), other_before);
}

#[test]
fn default_native_read_only_profile_remains_volatile_without_default_home_state() {
    let fixture = Fixture::new();
    child(
        &fixture,
        "volatile",
        None,
        &fixture.state(),
        &fixture.workspace(),
    );
    assert!(snapshot(&fixture.state()).is_empty());
    assert_eq!(
        std::fs::read_to_string(fixture.workspace().join("proof.txt")).unwrap(),
        SENTINEL
    );
}

const PROFILE_CASE: &str = "TROGONAI_AGENT_SDK_PROFILE_CASE";

const PROFILE_ACTION: &str = "TROGONAI_AGENT_SDK_PROFILE_ACTION";

const PROFILE_MARKER: &str = "SDK_PROFILE_CHILD_VERIFIED";

const PROFILE_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

#[derive(Clone, Copy)]
enum ProfileCase {
    Read,
    List,
    Glob,
    Grep,
    MissingRead,
    DeniedRead,
    Image,
}

impl ProfileCase {
    fn parse(value: &str) -> Self {
        match value {
            "read" => Self::Read,
            "list" => Self::List,
            "glob" => Self::Glob,
            "grep" => Self::Grep,
            "missing-read" => Self::MissingRead,
            "denied-read" => Self::DeniedRead,
            "image" => Self::Image,
            _ => panic!("unknown owned profile case"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::List => "list",
            Self::Glob => "glob",
            Self::Grep => "grep",
            Self::MissingRead => "missing-read",
            Self::DeniedRead => "denied-read",
            Self::Image => "image",
        }
    }

    fn call(self) -> ToolCall {
        let (tool, arguments) = match self {
            Self::Read => ("read_file", r#"{"path":"proof.txt"}"#),
            Self::List => ("list_files", r#"{"path":"."}"#),
            Self::Glob => ("glob_files", r#"{"pattern":"*.txt","path":"."}"#),
            Self::Grep => (
                "grep_files",
                r#"{"pattern":"canonical-completed-session-read-proof","path":"proof.txt"}"#,
            ),
            Self::MissingRead => ("read_file", r#"{"path":"absent.txt"}"#),
            Self::DeniedRead => ("read_file", r#"{"path":"proof.txt"}"#),
            Self::Image => ("read_file", r#"{"path":"image.png"}"#),
        };
        ToolCall::local(
            ToolCallId::new("profile-call").unwrap(),
            ToolName::new(tool).unwrap(),
            arguments.to_owned(),
        )
    }

    fn assert_actual(self, message: &Message) {
        let Message::ToolResult {
            tool_call_id,
            tool_name,
            content,
            status,
            memory,
            ..
        } = message
        else {
            panic!("actual registered tool result is required");
        };
        let call = self.call();
        assert_eq!(tool_call_id, &call.id);
        assert_eq!(tool_name, &call.name);
        assert!(!content.is_empty());
        if matches!(self, Self::DeniedRead) {
            assert_eq!(*status, ToolStatus::Denied);
        } else if matches!(self, Self::MissingRead) {
            assert_eq!(*status, ToolStatus::Error);
        } else {
            assert_eq!(*status, ToolStatus::Success);
        }
        match self {
            Self::Read | Self::Grep => assert!(content.contains(SENTINEL)),
            Self::List | Self::Glob => assert!(content.contains("proof.txt")),
            Self::MissingRead => assert!(content.contains("absent.txt")),
            Self::DeniedRead => {
                assert!(!content.contains(SENTINEL));
                if let Some(memory) = memory {
                    assert!(!memory.review_feedback());
                    assert!(memory.images().is_empty());
                }
            }
            Self::Image => {
                assert!(content.contains("image attached (image/png"));
                let images = memory.as_ref().expect("actual image memory").images();
                assert_eq!(
                    images.len(),
                    1,
                    "volatile companion establishes an actual image premise"
                );
                assert_eq!(images[0].mime_type, "image/png");
                assert_eq!(images[0].data, PROFILE_PNG);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum ProfileProviderMode {
    Create,
    UnadvertisedImage,
    Volatile,
    Continue,
    Forbid,
}

struct ProfileProvider {
    case: ProfileCase,
    mode: ProfileProviderMode,
    calls: AtomicUsize,
    proof: PathBuf,
    suffix: PathBuf,
}

impl ProfileProvider {
    fn new(case: ProfileCase, mode: ProfileProviderMode, root: &Path) -> Arc<Self> {
        Arc::new(Self {
            case,
            mode,
            calls: AtomicUsize::new(0),
            proof: root.join(format!("profile-{}-prefix.proof", case.name())),
            suffix: root.join(format!("profile-{}-continuation-suffix.proof", case.name())),
        })
    }
}

#[async_trait]
impl StreamProvider for ProfileProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request.model.as_str(), "gpt-4");
        let messages = conversation(&request);
        match (self.mode, index) {
            (
                ProfileProviderMode::Create
                | ProfileProviderMode::Volatile
                | ProfileProviderMode::UnadvertisedImage,
                0,
            ) => {
                assert_eq!(messages.len(), 1);
                let call = self.case.call();
                assert!(request.tools.iter().any(|tool| tool.name == call.name));
                Ok(Box::pin(futures_util::stream::iter(vec![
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
                ])))
            }
            (ProfileProviderMode::UnadvertisedImage, 1) => {
                assert_eq!(messages.len(), 3);
                assert!(matches!(messages[2], Message::ToolResult {
                    tool_call_id, tool_name, content, status: ToolStatus::Success,
                    memory: Some(memory), ..
                } if tool_call_id.as_str() == "profile-call"
                    && tool_name.as_str() == "read_file"
                    && content.contains("image attached (image/png")
                    && content.contains("Tool images were not sent: native image support is unconfirmed")
                    && memory.images().is_empty()));
                Ok(text(FIRST_FINAL))
            }
            (ProfileProviderMode::Create | ProfileProviderMode::Volatile, 1) => {
                assert_eq!(messages.len(), 3);
                self.case.assert_actual(messages[2]);
                let original: Vec<Message> =
                    messages.iter().map(|message| (**message).clone()).collect();
                let encoded = serde_json::to_vec(&original).unwrap();
                let decoded: Vec<Message> = serde_json::from_slice(&encoded).unwrap();
                assert_eq!(
                    decoded, original,
                    "test snapshot must preserve every original typed field"
                );
                std::fs::write(&self.proof, encoded).unwrap();
                println!("SDK_PROFILE_ACTUAL_RESULT={}", self.case.name());
                Ok(text(FIRST_FINAL))
            }
            (ProfileProviderMode::Volatile, 2) | (ProfileProviderMode::Continue, 0) => {
                assert!((5..=6).contains(&messages.len()));
                self.case.assert_actual(messages[2]);
                let original: Vec<Message> =
                    serde_json::from_slice(&std::fs::read(&self.proof).unwrap()).unwrap();
                let expected = if matches!(self.case, ProfileCase::DeniedRead) {
                    let Message::ToolResult {
                        content,
                        memory: None,
                        ..
                    } = &original[2]
                    else {
                        panic!("the actual live denied result must have no memory");
                    };
                    let memory = trogonai_harness_types::memory::ToolResultMemory::inline(
                        content.len(),
                        content.len(),
                        false,
                    );
                    let mut completed = original.clone();
                    completed[2] = completed[2].clone().remembering(memory);
                    completed
                } else {
                    original
                };
                let actual: Vec<Message> = messages[..3]
                    .iter()
                    .map(|message| (**message).clone())
                    .collect();
                assert_eq!(
                    actual, expected,
                    "each session must retain every typed field from its own real tool execution"
                );
                let suffix: Vec<Message> = messages[3..]
                    .iter()
                    .map(|message| (**message).clone())
                    .collect();
                // The answer, then the files its turn touched when it touched
                // any, then the next prompt.
                if suffix.len() == 3 {
                    assert!(matches!(&suffix[1], Message::User { content, images }
                        if content.starts_with("Session file evidence from previous tool execution. Re-read stale paths before relying on exact contents:\n- ")
                            && images.is_empty()));
                }
                assert!(
                    matches!(&suffix[0], Message::Assistant { content: Some(content), tool_calls, .. }
                    if content == FIRST_FINAL && tool_calls.is_empty())
                );
                assert!(
                    matches!(&suffix[suffix.len() - 1], Message::User { content, images }
                    if typed_prompt(content) == SECOND && images.is_empty())
                );
                if matches!(self.mode, ProfileProviderMode::Volatile) {
                    let encoded = serde_json::to_vec(&suffix).unwrap();
                    assert!(encoded.len() <= 1024 * 1024);
                    let decoded: Vec<Message> = serde_json::from_slice(&encoded).unwrap();
                    assert_eq!(decoded, suffix);
                    std::fs::write(&self.suffix, encoded).unwrap();
                } else {
                    let control: Vec<Message> =
                        serde_json::from_slice(&std::fs::read(&self.suffix).unwrap()).unwrap();
                    assert_eq!(
                        suffix, control,
                        "canonical context/final/fresh-prompt suffix must exactly match genuine volatile continuation"
                    );
                }
                Ok(text(SECOND_FINAL))
            }
            _ => panic!("reopen may not activate provider callbacks or redispatch old work"),
        }
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        assert!(!matches!(self.mode, ProfileProviderMode::Forbid));
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

fn profile_system(
    workspace: &Path,
    state: &Path,
    provider: Arc<ProfileProvider>,
    durable: bool,
) -> System {
    let host = if durable {
        LocalHost::durable_read_only(workspace, state).unwrap()
    } else {
        LocalHost::read_only(workspace).unwrap()
    };
    let profile = host.profile().unwrap();
    let profile = if matches!(provider.case, ProfileCase::DeniedRead) {
        profile
            .with_permission_rules(
                trogonai::PermissionMode::Ask,
                trogonai::PermissionRuleSet::new(vec![trogonai::PermissionRule::new(
                    "read_file",
                    "proof.txt",
                    trogonai::PermissionAction::Ask,
                )]),
            )
            .unwrap()
    } else {
        profile
    };
    let admit_images = matches!(provider.case, ProfileCase::Image)
        && !matches!(provider.mode, ProfileProviderMode::UnadvertisedImage);
    let builder = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider);
    let builder = if admit_images {
        builder.model_metadata(profile_image_model_metadata("gpt-4"))
    } else {
        builder
    };
    builder.build().unwrap()
}

fn profile_drive(session: &trogonai::Session, request: &str, prompt: &str, expected: &str) {
    let mut run =
        bounded(session.start(Prompt::identified(RequestId::new(request).unwrap(), prompt)))
            .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut events = 0;
    while let Some(event) = bounded(run.next()) {
        assert!(events < 512 && Instant::now() < deadline);
        events += 1;
        let event = event.unwrap();
        if let SessionEvent::ToolFinished { call_id, .. } = event.event {
            assert_eq!(call_id.as_str(), "profile-call");
            println!("SDK_PROFILE_TOOL_FINISHED");
        }
    }
    let outcome = bounded(run.finish()).unwrap();
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, expected);
}

fn profile_continue(session: &trogonai::Session) {
    let mut run = bounded(session.start(Prompt::identified(
        RequestId::new("profile-fresh-command").unwrap(),
        SECOND,
    )))
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut events = 0;
    while let Some(event) = bounded(run.next()) {
        assert!(events < 512 && Instant::now() < deadline);
        events += 1;
        assert!(!matches!(
            event.unwrap().event,
            SessionEvent::ToolStarted { .. } | SessionEvent::ToolFinished { .. }
        ));
    }
    let outcome = bounded(run.finish()).unwrap();
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, SECOND_FINAL);
}

#[test]
#[ignore = "owned child for public canonical read-only profile regressions"]
fn canonical_profile_child() {
    let case = ProfileCase::parse(&std::env::var(PROFILE_CASE).unwrap());
    let action = std::env::var(PROFILE_ACTION).unwrap();
    let root = PathBuf::from(std::env::var_os(CHILD_ROOT).unwrap());
    let state = root.join("state");
    let workspace = root.join("workspace");
    match action.as_str() {
        "volatile" | "create" => {
            let durable = action == "create";
            let provider = ProfileProvider::new(
                case,
                if durable {
                    ProfileProviderMode::Create
                } else {
                    ProfileProviderMode::Volatile
                },
                &root,
            );
            let system = profile_system(&workspace, &state, provider.clone(), durable);
            let session = bounded(system.open()).unwrap();
            assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
            let before_tools = snapshot(&workspace);
            if matches!(case, ProfileCase::DeniedRead) {
                denied_profile_drive(&session, &provider);
            } else {
                profile_drive(&session, "profile-first-command", FIRST, FIRST_FINAL);
            }
            assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
            assert_eq!(snapshot(&workspace), before_tools);
            if durable {
                assert!(
                    state
                        .join(session.id().as_str())
                        .join("session.json")
                        .is_file()
                );
                println!("{CREATED}{}", session.id().as_str());
            } else {
                assert!(snapshot(&state).is_empty());
                std::fs::remove_file(workspace.join("proof.txt")).unwrap();
                if matches!(case, ProfileCase::Image) {
                    std::fs::remove_file(workspace.join("image.png")).unwrap();
                }
                assert!(snapshot(&workspace).is_empty());
                profile_continue(&session);
                assert_eq!(provider.calls.load(Ordering::SeqCst), 3);
                assert!(snapshot(&state).is_empty());
                assert!(snapshot(&workspace).is_empty());
            }
        }
        "reopen" | "continue" => {
            let id = SessionId::new(std::env::var(CHILD_ID).unwrap()).unwrap();
            let provider = ProfileProvider::new(
                case,
                if action == "reopen" {
                    ProfileProviderMode::Forbid
                } else {
                    ProfileProviderMode::Continue
                },
                &root,
            );
            let system = profile_system(&workspace, &state, provider.clone(), true);
            let session =
                bounded(system.reopen(&id)).expect("normal native read-only result must reopen");
            assert_eq!(session.id(), &id);
            assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
            if action == "continue" {
                assert!(
                    snapshot(&workspace).is_empty(),
                    "old tool inputs are deliberately removed"
                );
                profile_continue(&session);
                assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
            }
        }
        _ => panic!("unknown owned profile action"),
    }
    println!("{PROFILE_MARKER}");
}

fn profile_child(
    fixture: &Fixture,
    case: ProfileCase,
    action: &str,
    id: Option<&SessionId>,
) -> String {
    let sequence = NEXT.fetch_add(1, Ordering::SeqCst);
    let output = fixture.0.join(format!(
        "profile-{}-{action}-{sequence}.child-output",
        case.name()
    ));
    let file = std::fs::File::create(&output).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "canonical_profile_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(PROFILE_CASE, case.name())
        .env(PROFILE_ACTION, action)
        .env(CHILD_ROOT, &fixture.0)
        .env("HOME", fixture.0.join("home"))
        .env_remove("TROGONAI_AGENT_HOME")
        .env_remove(CHILD_ID)
        .stdin(Stdio::null())
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .current_dir(&fixture.0);
    if let Some(id) = id {
        command.env(CHILD_ID, id.as_str());
    }
    let mut child = OwnedChild(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    let exit = loop {
        if let Some(exit) = child.0.try_wait().unwrap() {
            break exit;
        }
        assert!(
            Instant::now() < deadline,
            "owned profile child exceeded existing60second bound"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(std::fs::metadata(&output).unwrap().len() <= 1024 * 1024);
    let output = std::fs::read_to_string(output).unwrap();
    assert!(
        exit.success(),
        "public SDK profile {} action {action} failed: {output}",
        case.name()
    );
    assert!(
        output.contains(PROFILE_MARKER),
        "owned child must reach real acceptance marker: {output}"
    );
    assert!(
        std::fs::read_dir(fixture.0.join("home"))
            .unwrap()
            .next()
            .is_none()
    );
    output
}

fn profile_png_bytes() -> Vec<u8> {
    let mut buffer = 0_u32;
    let mut bits = 0;
    let mut bytes = Vec::new();
    for byte in PROFILE_PNG.bytes().take_while(|byte| *byte != b'=') {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("fixed PNG fixture is canonical base64"),
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    bytes
}

fn profile_journey(case: ProfileCase) {
    let fixture = Fixture::new();
    let control_fixture = Fixture::new();
    if matches!(case, ProfileCase::Image) {
        for workspace in [fixture.workspace(), control_fixture.workspace()] {
            std::fs::write(workspace.join("image.png"), profile_png_bytes()).unwrap();
        }
    }
    let before_tools = snapshot(&fixture.workspace());
    let control = profile_child(&control_fixture, case, "volatile", None);
    assert!(
        control.contains("SDK_PROFILE_ACTUAL_RESULT="),
        "real registered-tool setup must pass before canonical experiment"
    );
    assert!(snapshot(&control_fixture.workspace()).is_empty());
    assert!(snapshot(&control_fixture.state()).is_empty());
    let suffix = format!("profile-{}-continuation-suffix.proof", case.name());
    assert!(
        std::fs::metadata(control_fixture.0.join(&suffix))
            .unwrap()
            .len()
            <= 1024 * 1024
    );
    std::fs::copy(control_fixture.0.join(&suffix), fixture.0.join(&suffix)).unwrap();
    assert_eq!(snapshot(&fixture.workspace()), before_tools);
    let output = profile_child(&fixture, case, "create", None);
    assert!(output.contains("SDK_PROFILE_ACTUAL_RESULT="));
    assert_eq!(snapshot(&fixture.workspace()), before_tools);
    let ids: Vec<_> = output
        .lines()
        .filter_map(|line| line.split_once(CREATED).map(|(_, id)| id.trim()))
        .collect();
    assert_eq!(ids.len(), 1);
    let id = SessionId::new(ids[0]).unwrap();
    if matches!(case, ProfileCase::DeniedRead) {
        assert_actual_denied_result_flags(&fixture, &id);
    }
    let original = snapshot(&fixture.state());
    std::fs::remove_file(fixture.workspace().join("proof.txt")).unwrap();
    if matches!(case, ProfileCase::Image) {
        std::fs::remove_file(fixture.workspace().join("image.png")).unwrap();
    }
    profile_child(&fixture, case, "reopen", Some(&id));
    assert_eq!(
        snapshot(&fixture.state()),
        original,
        "pure reopen preserves canonical bytes"
    );
    assert!(snapshot(&fixture.workspace()).is_empty());
    profile_child(&fixture, case, "continue", Some(&id));
    assert!(snapshot(&fixture.workspace()).is_empty());
}

#[test]
fn canonical_profile_preserves_actual_read_file_result() {
    profile_journey(ProfileCase::Read);
}

#[test]
fn canonical_profile_preserves_actual_list_files_result() {
    profile_journey(ProfileCase::List);
}

#[test]
fn canonical_profile_preserves_actual_glob_files_result() {
    profile_journey(ProfileCase::Glob);
}

#[test]
fn canonical_profile_preserves_actual_grep_files_result() {
    profile_journey(ProfileCase::Grep);
}

#[test]
fn canonical_profile_preserves_actual_read_file_error_result() {
    profile_journey(ProfileCase::MissingRead);
}

#[test]
fn canonical_profile_preserves_actual_read_file_image_result() {
    profile_journey(ProfileCase::Image);
}

fn assert_saved_speed_is_read_without_mutation(speed: SavedSpeed) {
    let fixture = Fixture::new();
    let id = fixture.create();
    store_authentic_saved_speed(&fixture, &id, speed);
    let saved = snapshot(&fixture.state());
    std::fs::remove_file(fixture.workspace().join("proof.txt")).unwrap();
    let workspace_before = snapshot(&fixture.workspace());
    saved_speed_child(&fixture, &id);
    assert_eq!(
        snapshot(&fixture.state()),
        saved,
        "SDK reopen must not reconcile saved speed by rewriting canonical state",
    );
    assert_eq!(snapshot(&fixture.workspace()), workspace_before);
}

#[test]
fn canonical_fast_preference_is_not_rewritten_by_sdk_reopen() {
    assert_saved_speed_is_read_without_mutation(SavedSpeed::Fast);
}

#[test]
fn canonical_premium_preference_is_not_rewritten_by_sdk_reopen() {
    assert_saved_speed_is_read_without_mutation(SavedSpeed::Premium);
}

#[test]
#[ignore = "owned child for saved preference observational reopen regressions"]
fn saved_speed_reopen_child() {
    let root = PathBuf::from(std::env::var_os(CHILD_ROOT).unwrap());
    let state = PathBuf::from(std::env::var_os(CHILD_STATE).unwrap());
    let workspace = PathBuf::from(std::env::var_os(CHILD_WORKSPACE).unwrap());
    let id = SessionId::new(std::env::var(CHILD_ID).unwrap()).unwrap();
    assert!(root.is_absolute() && state.is_absolute() && workspace.is_absolute());
    assert!(
        state.starts_with(&root) && workspace.starts_with(&root) && !workspace.starts_with(&state)
    );
    let provider = Provider::new(ProviderMode::Forbid, &root);
    let system = configured(&workspace, &state, provider.clone(), true);
    match bounded(system.reopen(&id)) {
        Ok(session) => assert_eq!(session.id(), &id),
        Err(Error::Reopen(SessionReopenError::InvalidState)) => {}
        Err(other) => panic!("unsupported saved preferences require a typed refusal: {other}"),
    }
    assert_eq!(provider.calls(), 0);
    println!("{VERIFIED}");
}

fn saved_speed_child(fixture: &Fixture, id: &SessionId) {
    let sequence = NEXT.fetch_add(1, Ordering::SeqCst);
    let output = fixture
        .0
        .join(format!("saved-speed-reopen-{sequence}.child-output"));
    let file = std::fs::File::create(&output).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "saved_speed_reopen_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ROOT, &fixture.0)
        .env(CHILD_STATE, fixture.state())
        .env(CHILD_WORKSPACE, fixture.workspace())
        .env(CHILD_ID, id.as_str())
        .env("HOME", fixture.0.join("home"))
        .env_remove("TROGONAI_AGENT_HOME")
        .stdin(Stdio::null())
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .current_dir(&fixture.0);
    let mut child = OwnedChild(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    let exit = loop {
        if let Some(exit) = child.0.try_wait().unwrap() {
            break exit;
        }
        assert!(
            Instant::now() < deadline,
            "owned saved-speed child exceeded existing60second bound"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(std::fs::metadata(&output).unwrap().len() <= 1024 * 1024);
    let output = std::fs::read_to_string(output).unwrap();
    assert!(
        exit.success(),
        "SDK saved-speed reopen child failed: {output}"
    );
    assert!(
        output.contains(VERIFIED),
        "owned child must reach actual acceptance marker: {output}"
    );
    assert!(
        std::fs::read_dir(fixture.0.join("home"))
            .unwrap()
            .next()
            .is_none()
    );
}

fn profile_image_model_metadata(model: &str) -> trogonai::provider::ModelMetadata {
    trogonai::provider::ModelMetadata {
        name: None,
        id: ModelId::new(model).unwrap(),
        model_type: "language".to_owned(),
        released: 0,
        has_tool_use: true,
        has_reasoning: false,
        reasoning_efforts: Vec::new(),
        supports_fast_mode: false,
        premium_latency: Default::default(),
        has_vision: true,
        has_file_input: true,
        has_web_search: false,
        has_explicit_caching: false,
        has_implicit_caching: false,
        context_window: 0,
        max_tokens: 0,
        web_search_price: None,
    }
}

fn assert_image_provider_metadata(mode: ProfileProviderMode) {
    let fixture = Fixture::new();
    std::fs::write(fixture.workspace().join("image.png"), profile_png_bytes()).unwrap();
    let before = snapshot(&fixture.workspace());
    let provider = ProfileProvider::new(ProfileCase::Image, mode, &fixture.0);
    let system = profile_system(
        &fixture.workspace(),
        &fixture.state(),
        provider.clone(),
        false,
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    let session = bounded(system.open()).unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    profile_drive(&session, "image-metadata-first", FIRST, FIRST_FINAL);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(snapshot(&fixture.workspace()), before);
    assert!(snapshot(&fixture.state()).is_empty());
}

#[test]
fn image_provider_with_admitted_metadata_receives_actual_pixels() {
    assert_image_provider_metadata(ProfileProviderMode::Volatile);
}

#[test]
fn image_provider_without_admitted_metadata_remains_fail_closed() {
    assert_image_provider_metadata(ProfileProviderMode::UnadvertisedImage);
}

fn assert_mismatched_metadata_is_rejected(metadata_first: bool) {
    let fixture = Fixture::new();
    let before = snapshot(&fixture.workspace());
    let provider =
        ProfileProvider::new(ProfileCase::Image, ProfileProviderMode::Forbid, &fixture.0);
    let host = LocalHost::read_only(fixture.workspace()).unwrap();
    let builder = System::builder()
        .host(host.profile().unwrap())
        .provider(provider.clone());
    let model = ModelId::new("gpt-4").unwrap();
    let metadata = profile_image_model_metadata("different-model");
    let builder = if metadata_first {
        builder.model_metadata(metadata).model(model)
    } else {
        builder.model(model).model_metadata(metadata)
    };
    assert!(
        matches!(
            builder.build(),
            Err(Error::InvalidInput(
                "model metadata does not match selected model"
            ))
        ),
        "host metadata must never confer image support on a different selected model"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(snapshot(&fixture.workspace()), before);
    assert!(snapshot(&fixture.state()).is_empty());
}

#[test]
fn model_metadata_before_model_rejects_a_different_model() {
    assert_mismatched_metadata_is_rejected(true);
}

#[test]
fn model_metadata_after_model_rejects_a_different_model() {
    assert_mismatched_metadata_is_rejected(false);
}

const ADMISSION_SELECTED_MODEL: &str = "sdk/explicitly-selected-model";

const ADMISSION_FINAL: &str = "fresh-host-model-admitted";

struct PreferenceAdmissionProvider {
    calls: AtomicUsize,
    allow_selected_model: bool,
}

#[async_trait]
impl StreamProvider for PreferenceAdmissionProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(
            self.allow_selected_model,
            "unadmitted effort cannot dispatch a provider request"
        );
        assert_eq!(call, 0, "only the fresh identified prompt may dispatch");
        assert_eq!(
            request.model.as_str(),
            ADMISSION_SELECTED_MODEL,
            "saved canonical model cannot override the fresh explicit System model",
        );
        assert!(request.options.provider.reasoning.is_none());
        assert!(!request.options.provider.fast);
        assert!(!request.options.provider.service_tier.enabled());
        assert!(
            request
                .tools
                .iter()
                .all(|tool| !matches!(tool.name.as_str(), "write_file" | "edit_file" | "shell"))
        );
        Ok(text(ADMISSION_FINAL))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        panic!("observational reopen cannot query the provider to invent admission")
    }
}

fn store_authentic_unadmitted_effort(fixture: &Fixture, id: &SessionId) {
    use trogonai_harness_session::durable_state::DecodeLimits;
    use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
    use trogonai_harness_session::store_types::MAX_SESSION_BYTES;

    let store = canonical_fixture_store(fixture);
    let loaded = bounded(store.load_encoded(id)).unwrap().unwrap();
    assert!(loaded.value.len() <= MAX_SESSION_BYTES);
    let limits = || DecodeLimits {
        max_history_turns: MAX_SESSION_BYTES,
        max_value_bytes: MAX_SESSION_BYTES,
    };
    let mut state = decode_state(std::str::from_utf8(&loaded.value).unwrap(), limits()).unwrap();
    assert_eq!(&state.id, id);
    assert!(state.recovery_checkpoint.is_none());
    assert!(!state.history.turns().is_empty());
    assert_eq!(state.preferences.model.as_str(), "gpt-4");
    assert!(state.preferences.effort.is_default());
    assert!(!state.preferences.fast_mode);
    assert!(!state.preferences.service_tier.enabled());
    assert_eq!(
        state.workspace_root.as_path(),
        fixture.workspace().as_path()
    );
    state.preferences.effort = "high".parse().unwrap();
    let mut encoded = String::new();
    encode_state(&mut encoded, &state).unwrap();
    assert!(encoded.len() <= MAX_SESSION_BYTES);
    assert_eq!(decode_state(&encoded, limits()).unwrap(), state);
    let revision = bounded(store.commit_encoded(encoded.as_bytes(), Some(&loaded.revision)))
        .expect("real canonical CAS admits representable imported effort state");
    assert_ne!(revision, loaded.revision);
    let confirmed = bounded(store.load_encoded(id)).unwrap().unwrap();
    assert_eq!(confirmed.revision, revision);
    assert_eq!(
        decode_state(std::str::from_utf8(&confirmed.value).unwrap(), limits()).unwrap(),
        state,
        "native readback must preserve the complete imported state before SDK observation",
    );
}

#[test]
fn canonical_saved_model_cannot_override_fresh_explicit_model_dispatch() {
    let fixture = Fixture::new();
    let id = fixture.create();
    std::fs::remove_file(fixture.workspace().join("proof.txt")).unwrap();
    let workspace_before = snapshot(&fixture.workspace());
    preference_admission_child(&fixture, &id, "model");
    assert_eq!(snapshot(&fixture.workspace()), workspace_before);
}

#[test]
fn canonical_unadmitted_effort_is_refused_before_dispatch() {
    let fixture = Fixture::new();
    let id = fixture.create();
    store_authentic_unadmitted_effort(&fixture, &id);
    let saved = snapshot(&fixture.state());
    std::fs::remove_file(fixture.workspace().join("proof.txt")).unwrap();
    let workspace_before = snapshot(&fixture.workspace());
    preference_admission_child(&fixture, &id, "effort");
    assert_eq!(snapshot(&fixture.state()), saved);
    assert_eq!(snapshot(&fixture.workspace()), workspace_before);
}

#[test]
#[ignore = "owned child for canonical saved-preference admission regressions"]
fn preference_admission_reopen_child() {
    let case = std::env::var(CHILD_CASE).unwrap();
    assert!(matches!(case.as_str(), "model" | "effort"));
    let root = PathBuf::from(std::env::var_os(CHILD_ROOT).unwrap());
    let state = PathBuf::from(std::env::var_os(CHILD_STATE).unwrap());
    let workspace = PathBuf::from(std::env::var_os(CHILD_WORKSPACE).unwrap());
    let id = SessionId::new(std::env::var(CHILD_ID).unwrap()).unwrap();
    assert!(root.is_absolute() && state.is_absolute() && workspace.is_absolute());
    assert!(
        state.starts_with(&root) && workspace.starts_with(&root) && !workspace.starts_with(&state)
    );
    let provider = Arc::new(PreferenceAdmissionProvider {
        calls: AtomicUsize::new(0),
        allow_selected_model: case == "model",
    });
    let native = LocalHost::durable_read_only(&workspace, &state).unwrap();
    let model = if case == "model" {
        ADMISSION_SELECTED_MODEL
    } else {
        "gpt-4"
    };
    let system = System::builder()
        .host(native.profile().unwrap())
        .model(ModelId::new(model).unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();
    let before = snapshot(&state);
    let reopened = bounded(system.reopen(&id));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        snapshot(&state),
        before,
        "reopen or refusal must be observational"
    );
    match reopened {
        Err(Error::Reopen(SessionReopenError::InvalidState)) => {}
        Err(other) => panic!("saved-preference admission requires a typed refusal: {other}"),
        Ok(session) => {
            assert_eq!(session.id(), &id);
            assert_eq!(
                case, "model",
                "a fresh host with no reasoning metadata cannot admit imported nondefault effort",
            );
            drive(&session, "fresh-selected-model", SECOND, ADMISSION_FINAL);
            assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        }
    }
    println!("{VERIFIED}");
}

fn preference_admission_child(fixture: &Fixture, id: &SessionId, case: &str) {
    let sequence = NEXT.fetch_add(1, Ordering::SeqCst);
    let output = fixture.0.join(format!(
        "preference-admission-{case}-{sequence}.child-output"
    ));
    let file = std::fs::File::create(&output).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "preference_admission_reopen_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_CASE, case)
        .env(CHILD_ROOT, &fixture.0)
        .env(CHILD_STATE, fixture.state())
        .env(CHILD_WORKSPACE, fixture.workspace())
        .env(CHILD_ID, id.as_str())
        .env("HOME", fixture.0.join("home"))
        .env_remove("TROGONAI_AGENT_HOME")
        .stdin(Stdio::null())
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .current_dir(&fixture.0);
    let mut child = OwnedChild(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    let exit = loop {
        if let Some(exit) = child.0.try_wait().unwrap() {
            break exit;
        }
        assert!(
            Instant::now() < deadline,
            "owned preference-admission child exceeded existing60second bound"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(std::fs::metadata(&output).unwrap().len() <= 1024 * 1024);
    let output = std::fs::read_to_string(output).unwrap();
    assert!(
        exit.success(),
        "SDK preference-admission child failed: {output}"
    );
    assert!(
        output.contains(VERIFIED),
        "owned child must reach actual acceptance marker: {output}"
    );
    assert!(
        std::fs::read_dir(fixture.0.join("home"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[derive(Default)]
struct AdvertisedFastAdmissionProvider {
    callbacks: AtomicUsize,
}

#[async_trait]
impl StreamProvider for AdvertisedFastAdmissionProvider {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.callbacks.fetch_add(1, Ordering::SeqCst);
        panic!("advertised Fast capability cannot authorize provider dispatch on reopen")
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.callbacks.fetch_add(1, Ordering::SeqCst);
        panic!("immutable admitted metadata cannot require provider model lookup")
    }

    async fn premium_latency_capability(
        &self,
        _model: &ModelId,
        _routing: &trogonai_harness_types::ProviderRouting,
    ) -> Result<trogonai_harness_types::service_tier::PremiumLatencyCapability, ProviderError> {
        self.callbacks.fetch_add(1, Ordering::SeqCst);
        panic!("Fast capability metadata cannot request separate paid-tier authority on reopen")
    }
}

#[test]
fn canonical_fast_capability_does_not_authorize_saved_fast_preference() {
    let fixture = Fixture::new();
    let id = fixture.create();
    store_authentic_saved_speed(&fixture, &id, SavedSpeed::Fast);
    let saved = snapshot(&fixture.state());
    std::fs::remove_file(fixture.workspace().join("proof.txt")).unwrap();
    let workspace_before = snapshot(&fixture.workspace());
    advertised_fast_admission_child(&fixture, &id);
    assert_eq!(snapshot(&fixture.state()), saved);
    assert_eq!(snapshot(&fixture.workspace()), workspace_before);
}

#[test]
#[ignore = "owned child for capability versus saved Fast admission regression"]
fn advertised_fast_admission_reopen_child() {
    let root = PathBuf::from(std::env::var_os(CHILD_ROOT).unwrap());
    let state = PathBuf::from(std::env::var_os(CHILD_STATE).unwrap());
    let workspace = PathBuf::from(std::env::var_os(CHILD_WORKSPACE).unwrap());
    let id = SessionId::new(std::env::var(CHILD_ID).unwrap()).unwrap();
    assert!(root.is_absolute() && state.is_absolute() && workspace.is_absolute());
    assert!(
        state.starts_with(&root) && workspace.starts_with(&root) && !workspace.starts_with(&state)
    );
    let mut metadata = profile_image_model_metadata("gpt-4");
    metadata.supports_fast_mode = true;
    assert!(metadata.supports_fast_mode);
    assert!(!metadata.has_reasoning && metadata.reasoning_efforts.is_empty());
    assert_eq!(
        metadata.premium_latency,
        trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
    );
    let provider = Arc::new(AdvertisedFastAdmissionProvider::default());
    let native = LocalHost::durable_read_only(&workspace, &state).unwrap();
    let system = System::builder()
        .host(native.profile().unwrap())
        .model(ModelId::new("gpt-4").unwrap())
        .model_metadata(metadata)
        .provider(provider.clone())
        .build()
        .unwrap();
    let before = snapshot(&state);
    let reopened = bounded(system.reopen(&id));
    assert_eq!(provider.callbacks.load(Ordering::SeqCst), 0);
    assert_eq!(
        snapshot(&state),
        before,
        "admission must preserve all canonical bytes"
    );
    match reopened {
        Err(Error::Reopen(SessionReopenError::InvalidState)) => {}
        Err(other) => panic!("unadmitted saved Fast requires a typed refusal: {other}"),
        Ok(_) => panic!(
            "Fast capability information is not fresh SDK opt-in authority for a saved Fast preference"
        ),
    }
    println!("{VERIFIED}");
}

fn advertised_fast_admission_child(fixture: &Fixture, id: &SessionId) {
    let sequence = NEXT.fetch_add(1, Ordering::SeqCst);
    let output = fixture
        .0
        .join(format!("advertised-fast-admission-{sequence}.child-output"));
    let file = std::fs::File::create(&output).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "advertised_fast_admission_reopen_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ROOT, &fixture.0)
        .env(CHILD_STATE, fixture.state())
        .env(CHILD_WORKSPACE, fixture.workspace())
        .env(CHILD_ID, id.as_str())
        .env("HOME", fixture.0.join("home"))
        .env_remove("TROGONAI_AGENT_HOME")
        .stdin(Stdio::null())
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .current_dir(&fixture.0);
    let mut child = OwnedChild(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    let exit = loop {
        if let Some(exit) = child.0.try_wait().unwrap() {
            break exit;
        }
        assert!(
            Instant::now() < deadline,
            "owned advertised Fast child exceeded existing60second bound"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(std::fs::metadata(&output).unwrap().len() <= 1024 * 1024);
    let output = std::fs::read_to_string(output).unwrap();
    assert!(
        exit.success(),
        "SDK advertised Fast admission child failed: {output}"
    );
    assert!(
        output.contains(VERIFIED),
        "owned child must reach actual acceptance marker: {output}"
    );
    assert!(
        std::fs::read_dir(fixture.0.join("home"))
            .unwrap()
            .next()
            .is_none()
    );
}

fn denied_profile_drive(session: &trogonai::Session, provider: &ProfileProvider) {
    let mut run = bounded(session.start(Prompt::identified(
        RequestId::new("profile-first-command").unwrap(),
        FIRST,
    )))
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut events = 0;
    let mut questions = 0;
    let mut finished = 0;
    while let Some(event) = bounded(run.next()) {
        assert!(events < 512 && Instant::now() < deadline);
        events += 1;
        let envelope = event.unwrap();
        assert_eq!(envelope.session_id, *session.id());
        match envelope.event {
            SessionEvent::PermissionRequested {
                request_id,
                call_id,
                tool_name,
                arguments_json,
                ..
            } => {
                questions += 1;
                assert_eq!(questions, 1);
                assert_eq!(finished, 0);
                assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
                assert_eq!(call_id.as_str(), "profile-call");
                assert_eq!(tool_name.as_str(), "read_file");
                assert_eq!(arguments_json, r#"{"path":"proof.txt"}"#);
                let receipt = session
                    .respond_permission(
                        RequestId::new("profile-deny-read").unwrap(),
                        trogonai::PermissionAnswer {
                            session_id: envelope.session_id,
                            request_id,
                            call_id,
                            tool_name,
                            arguments_json,
                            choice: trogonai::PermissionOption::RejectOnce,
                        },
                    )
                    .expect("answer the actual pending native read question");
                assert_eq!(receipt.disposition, trogonai::CommandDisposition::Accepted);
            }
            SessionEvent::ToolFinished {
                call_id, result, ..
            } => {
                assert_eq!(questions, 1);
                assert_eq!(call_id.as_str(), "profile-call");
                if let Some(result) = result {
                    assert!(!result.contains(SENTINEL));
                }
                finished += 1;
            }
            _ => {}
        }
    }
    assert_eq!(questions, 1);
    assert_eq!(finished, 1);
    let outcome = bounded(run.finish()).unwrap();
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, FIRST_FINAL);
}

fn assert_actual_denied_result_flags(fixture: &Fixture, id: &SessionId) {
    use trogonai_harness_session::durable_state::DecodeLimits;
    use trogonai_harness_session::durable_state_codec::decode_state;
    use trogonai_harness_session::store_types::MAX_SESSION_BYTES;
    use trogonai_harness_types::history::HistoryTurn;
    use trogonai_harness_types::persisted_result::PersistedToolStatus;

    let before = snapshot(&fixture.state());
    let loaded = bounded(canonical_fixture_store(fixture).load_encoded(id))
        .unwrap()
        .unwrap();
    assert!(loaded.value.len() <= MAX_SESSION_BYTES);
    let state = decode_state(
        std::str::from_utf8(&loaded.value).unwrap(),
        DecodeLimits {
            max_history_turns: MAX_SESSION_BYTES,
            max_value_bytes: MAX_SESSION_BYTES,
        },
    )
    .unwrap();
    assert_eq!(&state.id, id);
    assert!(state.recovery_checkpoint.is_none());
    let results: Vec<_> = state
        .history
        .turns()
        .iter()
        .filter_map(|turn| match turn {
            HistoryTurn::Assistant(turn) => Some(turn),
            _ => None,
        })
        .flat_map(|turn| &turn.execution.tool_steps)
        .flat_map(|step| &step.tool_results)
        .collect();
    assert_eq!(results.len(), 1);
    let result = results[0];
    assert_eq!(result.call.as_str(), "profile-call");
    assert_eq!(result.tool_name.as_str(), "read_file");
    assert_eq!(result.status, PersistedToolStatus::Denied);
    assert!(!result.review_feedback);
    assert!(!result.memory.review_feedback());
    assert!(result.permission_feedback.is_empty());
    assert!(!result.output.contains(SENTINEL));
    assert_eq!(snapshot(&fixture.state()), before);
}

#[test]
fn canonical_profile_preserves_actual_permission_denied_read_result() {
    profile_journey(ProfileCase::DeniedRead);
}
