//! Pi driven through a real session over a scripted provider: what every
//! request carries, what its four tools do in a workspace on disk, and when
//! the older history is summarized.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::{Value, json};
use tempfile::TempDir;
use trogonai_harness_acp::jsonrpc::{AsyncByteSource, FrameSink};
use trogonai_harness_agent::builtin_prompt::{FINISH_REVIEW, TURN_GUIDANCE, WORKSPACE_SECTION};
use trogonai_harness_cli::entry::{AcpStandardStreams, EntryDeps, Machine, ProfileSeams};
use trogonai_harness_contracts::Tool;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_gateway::BASE_URL_ENV;
use trogonai_harness_gateway::model_catalog::{CatalogEntry, CatalogFailureError, CatalogRequest, CatalogSource};
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host_native::{SystemEntropy, open_profile_parent};
use trogonai_harness_pi::{PI_SUMMARY_RESERVE, PI_SYSTEM_PROMPT, launch, open};
use trogonai_harness_session::title_generation::INSTRUCTIONS_TEXT as TITLE_INSTRUCTIONS;
use trogonai_harness_style::{BashTool, EditTool, OutputShape, ReadTool, WriteTool};
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::service_tier::PremiumLatencyCapability;
use trogonai_harness_types::{FinishReason, Message, ModelId, Profile, ProviderUsage, ToolCall, ToolCallId, ToolName};

/// Nothing listens here, so a request that escapes the scripted provider fails
/// at once instead of reaching a real gateway.
const UNREACHABLE_GATEWAY: &str = "http://127.0.0.1:9";
const AGENTS_GUIDANCE: &str = "Run the tests before you finish.\n";
const CLAUDE_GUIDANCE: &str = "Fallback guidance only.\n";
const STACK_BYTES: usize = 64 * 1024 * 1024;
const TITLE: &str = "Scripted title";
/// A window small enough that a few scripted turns cross it less Pi's reserve.
const WINDOW: u32 = 20_000;
/// The input a turn's last request reports below the window less the reserve.
const BELOW: u64 = 1_500;
/// The input a turn's last request reports past the window less the reserve.
const PAST: u64 = 4_000;
/// What every request the harness makes to summarize history ends its source with.
const SUMMARY_REQUEST_MARKER: &str = "END OF HISTORICAL TRANSCRIPT.";
const SUMMARY: &str = "The user asked for MEMORY-OF-TASKS one and two; a notes file was written and edited.";
/// Words the pacing note uses whenever it speaks.
const PACING_WORDS: [&str; 2] = ["a step is one reply from you", "Steps left"];

/// What the scripted model does when asked for a turn.
enum Step {
    /// Calls one tool with these arguments.
    Call {
        id: &'static str,
        tool: &'static str,
        arguments: Value,
    },
    /// Answers in text, reporting this much input, and makes no call.
    Answer { text: &'static str, input: u64 },
}

/// One request, as the provider received it.
struct Seen {
    request: ProviderRequest,
    /// Whether it asked for a summary of older history rather than a turn.
    summary: bool,
}

#[derive(Default)]
struct Scripted {
    steps: Mutex<VecDeque<Step>>,
    seen: Mutex<Vec<Seen>>,
    /// Any call that names the session beside the conversation, which the
    /// profile's `session_titles` setting would make and Pi turns off.
    titles: Mutex<Vec<ProviderRequest>>,
}

impl Scripted {
    fn new(steps: impl IntoIterator<Item = Step>) -> Arc<Self> {
        Arc::new(Self {
            steps: Mutex::new(steps.into_iter().collect()),
            ..Self::default()
        })
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Vec<Seen>> {
        self.seen.lock().unwrap()
    }

    fn titles(&self) -> std::sync::MutexGuard<'_, Vec<ProviderRequest>> {
        self.titles.lock().unwrap()
    }
}

fn usage(input: u64) -> ProviderUsage {
    ProviderUsage {
        input_tokens: Some(input),
        output_tokens: Some(30),
        ..ProviderUsage::default()
    }
}

fn answer(text: &str, input: u64) -> Vec<Result<StreamEvent, ProviderError>> {
    vec![
        Ok(StreamEvent::Content(text.to_owned())),
        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: Some(text.to_owned()),
            usage: usage(input),
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        }))),
    ]
}

fn is_title_call(request: &ProviderRequest) -> bool {
    matches!(request.messages.first(), Some(Message::System { content }) if content == TITLE_INSTRUCTIONS)
}

fn is_summary_request(request: &ProviderRequest) -> bool {
    mentions(request, SUMMARY_REQUEST_MARKER)
}

#[async_trait]
impl StreamProvider for Scripted {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        if is_title_call(&request) {
            self.titles.lock().unwrap().push(request);
            return Ok(Box::pin(futures_util::stream::iter(answer(TITLE, BELOW))));
        }
        if is_summary_request(&request) {
            self.seen.lock().unwrap().push(Seen { request, summary: true });
            return Ok(Box::pin(futures_util::stream::iter(answer(SUMMARY, BELOW))));
        }
        self.seen.lock().unwrap().push(Seen {
            request,
            summary: false,
        });
        let Some(step) = self.steps.lock().unwrap().pop_front() else {
            return Err(ProviderError::Malformed("a request beyond the script".to_owned()));
        };
        let events = match step {
            Step::Call { id, tool, arguments } => {
                let id = ToolCallId::new(id).unwrap();
                let name = ToolName::from_static(tool);
                let arguments = serde_json::to_string(&arguments).unwrap();
                vec![
                    Ok(StreamEvent::ToolCallStarted {
                        id: id.clone(),
                        name: name.clone(),
                    }),
                    Ok(StreamEvent::ToolArguments {
                        id: id.clone(),
                        chunk: arguments.clone(),
                    }),
                    Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                        tool_calls: vec![ToolCall::local(id, name, arguments)],
                        usage: usage(BELOW),
                        finish_reason: Some(FinishReason::ToolCalls),
                        ..ProviderCompletion::default()
                    }))),
                ]
            }
            Step::Answer { text, input } => answer(text, input),
        };
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

/// A host-held catalog naming the session's model with a small window.
struct SmallWindow {
    model: ModelId,
}

#[async_trait]
impl CatalogSource for SmallWindow {
    async fn fetch(&self, _request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        Ok(vec![CatalogEntry {
            name: None,
            premium_latency: PremiumLatencyCapability::Unknown,
            id: self.model.clone(),
            model_type: "language".to_owned(),
            released: 0,
            has_tool_use: true,
            has_reasoning: false,
            reasoning_efforts: Vec::new(),
            supports_fast_mode: false,
            has_vision: false,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: WINDOW,
            max_tokens: 0,
            web_search_price: None,
        }])
    }
}

/// The program reads no standard input: its prompt comes from its arguments.
struct NoStreams;

struct NoPeer;

impl FrameSink for NoPeer {
    fn send(&mut self, _frame: &str) -> Result<(), String> {
        Ok(())
    }
}

impl AcpStandardStreams for NoStreams {
    fn acp_reader(&self) -> Result<Box<dyn AsyncByteSource>, String> {
        Err("Pi reads no standard input".to_owned())
    }

    fn acp_writer(&self) -> Box<dyn FrameSink> {
        Box::new(NoPeer)
    }
}

/// A profile and a workspace on disk, under one temporary directory.
struct Rig {
    _root: TempDir,
    work: PathBuf,
    deps: EntryDeps,
}

fn rig(guidance: &[(&str, &str)]) -> Rig {
    let root = tempfile::tempdir().unwrap();
    // The profile is opened without following links, and a temporary
    // directory is often reached through one.
    let base = std::fs::canonicalize(root.path()).unwrap();
    let home = base.join("home");
    let work = base.join("work");
    std::fs::create_dir_all(&work).unwrap();
    for (name, content) in guidance {
        std::fs::write(work.join(name), content).unwrap();
    }
    let machine = Machine::over(
        Arc::new(MapEnvironment::new().with(BASE_URL_ENV, UNREACHABLE_GATEWAY)),
        work.clone(),
        SystemEntropy::open().unwrap(),
        Arc::new(NoStreams),
    );
    let handle = open_profile_parent(&Profile::in_home(&home), Some(&home), true)
        .unwrap()
        .unwrap();
    let profile = ProfileSeams::over(&machine, handle, home);
    Rig {
        _root: root,
        work,
        deps: EntryDeps::over(machine, profile),
    }
}

/// Opens a Pi session in `rig` whose model calls go to `provider` and whose
/// model has a window of [`WINDOW`] tokens.
fn session(
    rig: &Rig,
    provider: &Arc<Scripted>,
) -> trogonai_harness_style::StyleSession<trogonai_harness_cli::entry::embedded::Transport> {
    let mut composed = launch(&rig.deps).unwrap();
    let model = composed.cfg.default_model.clone();
    composed.cfg = composed
        .cfg
        .with_stream_provider(provider.clone())
        .with_model_catalog(Arc::new(SmallWindow { model }));
    open(&rig.deps, composed).unwrap()
}

/// Runs `body` on a thread with room for a whole agent turn on its stack.
fn on_big_stack(body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

fn text(message: &Message) -> String {
    match message {
        Message::System { content }
        | Message::User { content, .. }
        | Message::PermissionFeedback { content, .. }
        | Message::ToolResult { content, .. } => content.clone(),
        Message::Assistant {
            content, tool_calls, ..
        } => {
            let mut text = content.clone().unwrap_or_default();
            for call in tool_calls {
                text.push_str(&call.arguments_json);
            }
            text
        }
        Message::ContextNote { note } => note.text.clone(),
        other => format!("{other:?}"),
    }
}

fn mentions(request: &ProviderRequest, needle: &str) -> bool {
    request.messages.iter().any(|message| text(message).contains(needle))
}

fn systems(request: &ProviderRequest) -> Vec<&str> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::System { content } => Some(content.as_str()),
            _ => None,
        })
        .collect()
}

fn users(request: &ProviderRequest) -> Vec<&str> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::User { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect()
}

/// The result each tool call in `request` got back, by the tool's name, in order.
fn results(request: &ProviderRequest) -> Vec<(String, &str)> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { tool_name, content, .. } => Some((tool_name.to_string(), content.as_str())),
            _ => None,
        })
        .collect()
}

/// The first line of a built-in text, enough to recognize it anywhere.
fn opening(builtin: &str) -> &str {
    builtin.lines().find(|line| !line.trim().is_empty()).unwrap_or(builtin)
}

fn prompt_with(file: &str, guidance: &str) -> String {
    format!(
        "{PI_SYSTEM_PROMPT}\n\n# Project context\n\nFrom {file}:\n\n{}",
        guidance.trim_end()
    )
}

#[test]
fn a_pi_session_offers_four_tools_and_summarizes_only_past_the_reserve() {
    on_big_stack(pi_session);
}

#[allow(clippy::too_many_lines)]
fn pi_session() {
    let rig = rig(&[("AGENTS.md", AGENTS_GUIDANCE), ("CLAUDE.md", CLAUDE_GUIDANCE)]);
    let provider = Scripted::new([
        Step::Call {
            id: "call-bash",
            tool: "bash",
            arguments: json!({"command": "seq 1 2500; exit 3"}),
        },
        Step::Call {
            id: "call-write",
            tool: "write",
            arguments: json!({"path": "notes/a.txt", "content": "alpha\nbeta\n"}),
        },
        Step::Call {
            id: "call-edit",
            tool: "edit",
            arguments: json!({"path": "notes/a.txt", "old_text": "beta", "new_text": "gamma"}),
        },
        Step::Call {
            id: "call-read",
            tool: "read",
            arguments: json!({"path": "notes/a.txt", "offset": 2}),
        },
        Step::Answer {
            text: "done one",
            input: BELOW,
        },
        Step::Answer {
            text: "done two",
            input: BELOW,
        },
        Step::Answer {
            text: "done three",
            input: PAST,
        },
        Step::Answer {
            text: "done four",
            input: BELOW,
        },
    ]);
    let session = session(&rig, &provider);

    let first = block_on(session.prompt("first task MARKER-ONE")).expect("the first turn finishes");
    let second = block_on(session.prompt("second task MARKER-TWO")).expect("the second turn finishes");
    let third = block_on(session.prompt("third task MARKER-THREE")).expect("the third turn finishes");
    let fourth = block_on(session.prompt("fourth task MARKER-FOUR")).expect("the fourth turn finishes");
    session.close();

    assert_eq!(first.answer, "done one");
    assert_eq!(second.answer, "done two");
    assert_eq!(third.answer, "done three");
    assert_eq!(fourth.answer, "done four");

    // The profile's `session_titles` setting is on by default, and still no
    // call beside the conversation names the session.
    assert!(provider.titles().is_empty(), "no call names the session");

    // Five requests for the first turn's four calls and answer, one each for
    // the next three turns, and one summary: after the third turn, the first
    // whose last request reached the window less the reserve.
    let seen = provider.seen();
    let kinds: Vec<bool> = seen.iter().map(|seen| seen.summary).collect();
    assert_eq!(
        kinds,
        [false, false, false, false, false, false, false, true, false],
        "the requests in order, true where one asked for a summary"
    );
    assert!(u64::from(WINDOW - PI_SUMMARY_RESERVE) > BELOW && u64::from(WINDOW - PI_SUMMARY_RESERVE) <= PAST);

    // A request lists its tools by name, whatever order the style built them in.
    let offered = [
        BashTool::new(OutputShape::pi()).spec().clone(),
        EditTool::new().spec().clone(),
        ReadTool::new(OutputShape::pi()).spec().clone(),
        WriteTool::new().spec().clone(),
    ];
    let names: Vec<&str> = offered.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(names, ["bash", "edit", "read", "write"]);
    let required: Vec<&Value> = offered.iter().map(|spec| &spec.input_schema["required"]).collect();
    assert_eq!(
        required,
        [
            &json!(["command"]),
            &json!(["path", "old_text", "new_text"]),
            &json!(["path"]),
            &json!(["path", "content"]),
        ]
    );
    let expected_prompt = prompt_with("AGENTS.md", AGENTS_GUIDANCE);
    assert_eq!(
        expected_prompt,
        "You are a coding agent working in the repository at the current directory. You have four tools: read a file, run a bash command, edit a file by replacing exact text, and write a whole file. Prefer reading before editing, keep changes small, and verify them by running the project's own checks. When you are done, reply briefly with what you changed.\n\n# Project context\n\nFrom AGENTS.md:\n\nRun the tests before you finish."
    );
    let workspace = rig.work.display().to_string();
    for (index, Seen { request, summary }) in seen.iter().enumerate() {
        if *summary {
            continue;
        }
        assert_eq!(request.tools, offered, "request {index} offers the four tools alone");
        assert!(
            request.selected_dynamic.is_empty(),
            "request {index} offers no MCP tool"
        );
        let systems = systems(request);
        assert_eq!(
            systems.first().copied(),
            Some(expected_prompt.as_str()),
            "request {index} opens with Pi's prompt and AGENTS.md"
        );
        assert!(
            matches!(request.messages.first(), Some(Message::System { .. })),
            "request {index} opens with the system prompt"
        );
        for message in &request.messages {
            assert!(
                !matches!(
                    message,
                    Message::ContextSnapshot { .. }
                        | Message::ContextNote { .. }
                        | Message::ExternalObservation { .. }
                        | Message::PermissionFeedback { .. }
                ),
                "request {index} carries runtime context: {message:?}"
            );
        }
        for builtin in [TURN_GUIDANCE, FINISH_REVIEW, WORKSPACE_SECTION] {
            assert!(
                !mentions(request, opening(builtin)),
                "request {index} carries built-in guidance: {}",
                opening(builtin)
            );
        }
        for words in PACING_WORDS {
            assert!(!mentions(request, words), "request {index} paces the turn: {words}");
        }
        assert!(!mentions(request, &workspace), "request {index} names the workspace");
        assert!(
            !mentions(request, CLAUDE_GUIDANCE.trim()),
            "request {index} read CLAUDE.md beside AGENTS.md"
        );
        assert!(
            !mentions(request, "<instructions source="),
            "request {index} puts guidance in front of a prompt"
        );
    }

    // Until the summary, each request carries one system message and every
    // prompt so far, whole.
    for (index, Seen { request, .. }) in seen.iter().enumerate().take(7) {
        assert_eq!(systems(request).len(), 1, "request {index} system messages");
        assert!(
            mentions(request, "first task MARKER-ONE"),
            "request {index} keeps the first prompt"
        );
    }
    assert!(mentions(&seen[6].request, "second task MARKER-TWO"));
    assert_eq!(users(&seen[0].request), ["first task MARKER-ONE"]);

    // The four tools ran in the workspace, without asking anyone.
    let returned = results(&seen[4].request);
    let tools: Vec<&str> = returned.iter().map(|(tool, _)| tool.as_str()).collect();
    assert_eq!(tools, ["bash", "write", "edit", "read"]);
    let bash = returned[0].1;
    assert!(
        bash.contains("[500 lines and 1892 bytes omitted]\n501\n"),
        "bash keeps the last 2000 lines and says what it left out: {}",
        &bash[..bash.len().min(200)]
    );
    assert!(!bash.contains("\n500\n"), "bash drops the head");
    assert!(
        bash.contains("2500\n[exit code 3, elapsed "),
        "bash ends with the exit code: {}",
        &bash[bash.len().saturating_sub(200)..]
    );
    assert!(
        returned[1].1.contains("Wrote 11 bytes to notes/a.txt."),
        "{}",
        returned[1].1
    );
    assert!(
        returned[2].1.contains("Replaced one place in notes/a.txt."),
        "{}",
        returned[2].1
    );
    assert!(
        returned[3].1.contains("gamma\n"),
        "read sees the edit: {}",
        returned[3].1
    );
    assert!(
        !returned[3].1.contains("alpha"),
        "read starts at its offset: {}",
        returned[3].1
    );
    assert_eq!(
        std::fs::read_to_string(rig.work.join("notes/a.txt")).unwrap(),
        "alpha\ngamma\n"
    );

    // The summary covers the turns before the last one, and the next turn is
    // built from it instead of from them.
    let summary = &seen[7].request;
    assert!(
        mentions(summary, "first task MARKER-ONE"),
        "the summary reads the first turn"
    );
    assert!(
        mentions(summary, "second task MARKER-TWO"),
        "the summary reads the second turn"
    );
    let after = &seen[8].request;
    assert!(mentions(after, SUMMARY), "the fourth turn carries the summary");
    assert!(!mentions(after, "MARKER-ONE"), "the first turn is summarized away");
    assert!(!mentions(after, "MARKER-TWO"), "the second turn is summarized away");
    assert!(mentions(after, "third task MARKER-THREE"), "the last turn stays whole");
    assert!(mentions(after, "fourth task MARKER-FOUR"));
}

#[test]
fn a_workspace_without_agents_md_gets_claude_md_in_the_system_prompt() {
    on_big_stack(|| {
        let rig = rig(&[("CLAUDE.md", CLAUDE_GUIDANCE)]);
        let provider = Scripted::new([Step::Answer {
            text: "ok",
            input: BELOW,
        }]);
        let session = session(&rig, &provider);
        let reply = block_on(session.prompt("hello")).expect("the turn finishes");
        session.close();

        assert_eq!(reply.answer, "ok");
        assert!(provider.titles().is_empty(), "no call names the session");
        let seen = provider.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            systems(&seen[0].request),
            [
                "You are a coding agent working in the repository at the current directory. You have four tools: read a file, run a bash command, edit a file by replacing exact text, and write a whole file. Prefer reading before editing, keep changes small, and verify them by running the project's own checks. When you are done, reply briefly with what you changed.\n\n# Project context\n\nFrom CLAUDE.md:\n\nFallback guidance only."
            ]
        );
        assert_eq!(users(&seen[0].request), ["hello"]);
    });
}

#[test]
fn a_workspace_without_guidance_gets_the_prompt_alone() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([Step::Answer {
            text: "ok",
            input: BELOW,
        }]);
        let session = session(&rig, &provider);
        block_on(session.prompt("hello")).expect("the turn finishes");
        session.close();

        let seen = provider.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(systems(&seen[0].request), [PI_SYSTEM_PROMPT]);
    });
}

#[test]
fn a_first_turn_past_the_reserve_has_nothing_older_to_summarize() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([
            Step::Answer {
                text: "one",
                input: PAST,
            },
            Step::Answer {
                text: "two",
                input: BELOW,
            },
        ]);
        let session = session(&rig, &provider);
        block_on(session.prompt("first")).expect("the first turn finishes");
        let second = block_on(session.prompt("second")).expect("the second turn finishes");
        session.close();

        assert_eq!(second.answer, "two");
        let seen = provider.seen();
        let kinds: Vec<bool> = seen.iter().map(|seen| seen.summary).collect();
        assert_eq!(kinds, [false, false], "no summary request is made");
        assert!(mentions(&seen[1].request, "first"), "the first turn is kept whole");
    });
}
