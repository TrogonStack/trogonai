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
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_gateway::BASE_URL_ENV;
use trogonai_harness_gateway::model_catalog::{CatalogEntry, CatalogFailureError, CatalogRequest, CatalogSource};
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host_native::{SystemEntropy, open_profile_parent};
use trogonai_harness_pi::{PI_SUMMARY_RESERVE, PI_SYSTEM_PROMPT, launch, open};
use trogonai_harness_session::title_generation::INSTRUCTIONS_TEXT as TITLE_INSTRUCTIONS;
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
/// A window large enough to send a history that is past keepRecentTokens.
const WIDE_WINDOW: u32 = 80_000;
/// The input a turn's last request reports below the window less the reserve.
const BELOW: u64 = 1_500;
/// The input a turn's last request reports past the window less the reserve.
const PAST: u64 = 4_000;
/// The input a turn reports past a wide window less Pi's reserve.
const PAST_WIDE: u64 = 70_000;
/// Past the wide-window reserve, and still inside the input the next request
/// can send after that usage is known.
const PAST_BEFORE_NEXT: u64 = 64_000;
/// What every request the harness makes to summarize history ends its source with.
const SUMMARY_REQUEST_MARKER: &str = "END OF HISTORICAL TRANSCRIPT.";
/// Enough four-letter words that two turns together pass Pi's keep-recent region.
const HALF_KEEP_RECENT: usize = 12_000;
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
    /// Calls one tool and reports this much input.
    CallPast {
        id: &'static str,
        tool: &'static str,
        arguments: Value,
        input: u64,
        prefix: Option<String>,
    },
    /// Answers in text, reporting this much input, and makes no call.
    Answer { text: &'static str, input: u64 },
    /// Refuses the request as too long for the window.
    Overflow,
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

fn tool_call(
    id: &'static str,
    tool: &'static str,
    arguments: Value,
    input: u64,
    prefix: Option<String>,
) -> Vec<Result<StreamEvent, ProviderError>> {
    let id = ToolCallId::new(id).unwrap();
    let name = ToolName::from_static(tool);
    let arguments = serde_json::to_string(&arguments).unwrap();
    let mut events = Vec::new();
    if let Some(text) = &prefix {
        events.push(Ok(StreamEvent::Content(text.clone())));
    }
    events.extend([
        Ok(StreamEvent::ToolCallStarted {
            id: id.clone(),
            name: name.clone(),
        }),
        Ok(StreamEvent::ToolArguments {
            id: id.clone(),
            chunk: arguments.clone(),
        }),
        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: prefix,
            tool_calls: vec![ToolCall::local(id, name, arguments)],
            usage: usage(input),
            finish_reason: Some(FinishReason::ToolCalls),
            ..ProviderCompletion::default()
        }))),
    ]);
    events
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
            Step::Call { id, tool, arguments } => tool_call(id, tool, arguments, BELOW, None),
            Step::CallPast {
                id,
                tool,
                arguments,
                input,
                prefix,
            } => tool_call(id, tool, arguments, input, prefix),
            Step::Answer { text, input } => answer(text, input),
            Step::Overflow => {
                return Err(ProviderError::BadRequest(
                    "prompt is too long: 90000 tokens > 80000 maximum".to_owned(),
                ));
            }
        };
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

/// A host-held catalog naming the session's model with a chosen window.
struct CatalogWindow {
    model: ModelId,
    window: u32,
}

#[async_trait]
impl CatalogSource for CatalogWindow {
    async fn fetch(&self, _request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        Ok(vec![CatalogEntry {
            name: None,
            premium_latency: PremiumLatencyCapability::Unknown,
            id: self.model.clone(),
            model_type: "language".to_owned(),
            released: 0,
            has_tool_use: true,
            has_reasoning: true,
            reasoning_efforts: vec!["medium".parse().unwrap(), "high".parse().unwrap()],
            supports_fast_mode: false,
            has_vision: false,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: self.window,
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
    session_with_window(rig, provider, WINDOW)
}

/// Opens a Pi session whose model reports `window` tokens of context.
fn session_with_window(
    rig: &Rig,
    provider: &Arc<Scripted>,
    window: u32,
) -> trogonai_harness_style::StyleSession<trogonai_harness_cli::entry::embedded::Transport> {
    let mut composed = launch(&rig.deps).unwrap();
    let model = composed.cfg.default_model.clone();
    composed.cfg = composed
        .cfg
        .with_stream_provider(provider.clone())
        .with_model_catalog(Arc::new(CatalogWindow { model, window }));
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
            arguments: json!({
                "path": "notes/a.txt",
                "edits": [{"oldText": "beta", "newText": "gamma"}]
            }),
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
    let directory = session.paths().transcript().parent().unwrap().to_path_buf();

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

    // Five requests for the first turn's four calls and answer, then one each
    // for the next three turns. The third turn is past the reserve, but this
    // conversation is still under keepRecentTokens, so nothing older is
    // summarized away.
    let seen = provider.seen();
    let kinds: Vec<bool> = seen.iter().map(|seen| seen.summary).collect();
    assert_eq!(
        kinds,
        [false, false, false, false, false, false, false, false],
        "the requests in order, true where one asked for a summary"
    );
    assert!(u64::from(WINDOW - PI_SUMMARY_RESERVE) > BELOW && u64::from(WINDOW - PI_SUMMARY_RESERVE) < PAST);

    // The model sees the order selected at the composition root.
    let style = trogonai_harness_pi::pi();
    let offered: Vec<_> = (style.tools)(style.output)
        .iter()
        .map(|tool| tool.spec().clone())
        .collect();
    let names: Vec<&str> = offered.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(names, ["read", "bash", "edit", "write"]);
    let required: Vec<&Value> = offered.iter().map(|spec| &spec.input_schema["required"]).collect();
    assert_eq!(
        required,
        [
            &json!(["path"]),
            &json!(["command"]),
            &json!(["path", "edits"]),
            &json!(["path", "content"]),
        ]
    );
    let workspace = rig.work.display().to_string();
    for (index, Seen { request, summary }) in seen.iter().enumerate() {
        if *summary {
            continue;
        }
        let body: Value = serde_json::from_str(&trogonai_harness_gateway::request_body(request).unwrap()).unwrap();
        assert_eq!(body["reasoning"], "medium", "Pi request {index}");
        assert_eq!(request.tools, offered, "request {index} offers the four tools alone");
        for spec in &request.tools {
            assert!(spec.input_schema.get("additionalProperties").is_none());
        }
        let read = &request.tools[0].input_schema["properties"];
        for key in ["offset", "limit"] {
            assert_eq!(read[key]["type"], "number");
            assert!(read[key].get("minimum").is_none());
        }
        let item = &request.tools[2].input_schema["properties"]["edits"]["items"];
        assert!(item.get("additionalProperties").is_none());
        assert!(
            request.selected_dynamic.is_empty(),
            "request {index} offers no MCP tool"
        );
        let systems = systems(request);
        let system = systems.first().copied().unwrap_or_default();
        assert!(system.starts_with(PI_SYSTEM_PROMPT), "request {index} {system}");
        assert!(system.contains("<cwd>"), "request {index} {system}");
        assert!(system.contains(&workspace), "request {index} names cwd");
        assert!(
            system.contains(AGENTS_GUIDANCE.trim()),
            "request {index} opens with AGENTS.md"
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
        assert!(mentions(request, &workspace), "request {index} names the workspace");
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
    let (tail, notice) = bash
        .split_once("\n\n[Showing lines 501-2500 of 2500. Full output: ")
        .expect("Pi identifies the exact range and the recovery file");
    let path = notice
        .strip_suffix("]\n\nCommand exited with code 3")
        .expect("the exit code follows the recovery notice");
    let lines: Vec<_> = (1..=2500).map(|line| line.to_string()).collect();
    assert_eq!(tail, lines[500..].join("\n"));
    assert!(std::path::Path::new(path).starts_with(directory.join(".bash-output")));
    assert!(!rig.work.join(".bash-output").exists());
    assert_eq!(
        std::fs::read_to_string(path).expect("the advertised output is readable"),
        format!("{}\n", lines.join("\n"))
    );
    assert!(
        returned[1].1.contains("Successfully wrote to notes/a.txt"),
        "{}",
        returned[1].1
    );
    assert!(
        returned[2]
            .1
            .contains("Successfully replaced 1 block(s) in notes/a.txt."),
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

    let after = &seen[7].request;
    assert!(
        mentions(after, "MARKER-ONE"),
        "recent history under keepRecentTokens stays"
    );
    assert!(mentions(after, "MARKER-TWO"));
    assert!(mentions(after, "third task MARKER-THREE"));
    assert!(mentions(after, "fourth task MARKER-FOUR"));
    assert!(!mentions(after, SUMMARY), "nothing older needed a summary");
}

#[test]
fn a_pi_session_summarizes_only_history_older_than_keep_recent() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let older = format!("first task MARKER-OLD {}", "word ".repeat(HALF_KEEP_RECENT));
        let mid = format!("second task MARKER-MID {}", "keep ".repeat(HALF_KEEP_RECENT));
        let recent = format!("third task MARKER-RECENT {}", "stay ".repeat(HALF_KEEP_RECENT));
        let provider = Scripted::new([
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
                input: PAST_WIDE,
            },
            Step::Answer {
                text: "done four",
                input: BELOW,
            },
        ]);
        let session = session_with_window(&rig, &provider, WIDE_WINDOW);
        block_on(session.prompt(&older)).expect("the first turn finishes");
        block_on(session.prompt(&mid)).expect("the second turn finishes");
        block_on(session.prompt(&recent)).expect("the third turn finishes");
        let fourth = block_on(session.prompt("fourth task MARKER-FOUR")).expect("the fourth turn finishes");
        session.close();

        assert_eq!(fourth.answer, "done four");
        let seen = provider.seen();
        let kinds: Vec<bool> = seen.iter().map(|seen| seen.summary).collect();
        assert_eq!(
            kinds,
            [false, false, false, true, false],
            "one summary after the turn past the reserve"
        );
        let summary = &seen[3].request;
        assert!(mentions(summary, "MARKER-OLD"), "the summary reads the older turn");
        let after = &seen[4].request;
        assert!(mentions(after, SUMMARY), "the next turn carries the summary");
        assert!(!mentions(after, "MARKER-OLD"), "the older turn is summarized away");
        assert!(
            mentions(after, "MARKER-MID"),
            "the turn still inside keepRecentTokens stays"
        );
        assert!(mentions(after, "MARKER-RECENT"), "the recent turn stays whole");
        assert!(mentions(after, "fourth task MARKER-FOUR"));
    });
}

#[test]
fn a_later_pi_compaction_reads_the_previous_summary() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let first = format!("first task MARKER-OLD {}", "word ".repeat(HALF_KEEP_RECENT));
        let second = format!("second task MARKER-MID {}", "keep ".repeat(HALF_KEEP_RECENT));
        let third = format!("third task MARKER-RECENT {}", "stay ".repeat(HALF_KEEP_RECENT));
        let fourth = format!("fourth task MARKER-NEXT {}", "next ".repeat(HALF_KEEP_RECENT));
        let provider = Scripted::new([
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
                input: PAST_WIDE,
            },
            Step::Answer {
                text: "done four",
                input: PAST_WIDE,
            },
            Step::Answer {
                text: "done five",
                input: BELOW,
            },
        ]);
        let session = session_with_window(&rig, &provider, WIDE_WINDOW);
        block_on(session.prompt(&first)).expect("the first turn finishes");
        block_on(session.prompt(&second)).expect("the second turn finishes");
        block_on(session.prompt(&third)).expect("the third turn finishes");
        block_on(session.prompt(&fourth)).expect("the fourth turn finishes");
        let fifth = block_on(session.prompt("fifth task MARKER-FIVE")).expect("the fifth turn finishes");
        session.close();

        assert_eq!(fifth.answer, "done five");
        let seen = provider.seen();
        let kinds: Vec<bool> = seen.iter().map(|seen| seen.summary).collect();
        assert_eq!(
            kinds,
            [false, false, false, true, false, true, false],
            "a summary after each turn that left older history past keep recent"
        );
        assert!(
            mentions(&seen[5].request, SUMMARY),
            "the second summary updates the previous summary"
        );
        assert!(
            mentions(&seen[5].request, "MARKER-MID"),
            "the second summary reads the turn after the first summary"
        );
        let after = &seen[6].request;
        assert!(mentions(after, SUMMARY));
        assert!(!mentions(after, "MARKER-OLD"));
        assert!(
            !mentions(after, "MARKER-MID"),
            "the mid turn is folded into the updated summary"
        );
        assert!(mentions(after, "MARKER-RECENT"));
        assert!(mentions(after, "MARKER-NEXT"));
        assert!(mentions(after, "fifth task MARKER-FIVE"));
    });
}

#[test]
fn a_pi_overflow_compacts_once_and_retries_without_repeating_a_command() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let older = format!("first task MARKER-OLD {}", "word ".repeat(HALF_KEEP_RECENT));
        let mid = format!("second task MARKER-MID {}", "keep ".repeat(HALF_KEEP_RECENT));
        let recent = format!("third task MARKER-RECENT {}", "stay ".repeat(HALF_KEEP_RECENT));
        let provider = Scripted::new([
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
                input: BELOW,
            },
            Step::Call {
                id: "call-bash",
                tool: "bash",
                arguments: json!({"command": "printf 'once\\n' >> overflow.txt"}),
            },
            Step::Overflow,
            Step::Answer {
                text: "recovered",
                input: BELOW,
            },
        ]);
        let session = session_with_window(&rig, &provider, WIDE_WINDOW);
        block_on(session.prompt(&older)).expect("the first turn finishes");
        block_on(session.prompt(&mid)).expect("the second turn finishes");
        block_on(session.prompt(&recent)).expect("the third turn finishes");
        let fourth = block_on(session.prompt("fourth task MARKER-FOUR")).expect("the overflowed turn recovers");
        session.close();

        assert_eq!(fourth.answer, "recovered");
        assert_eq!(
            std::fs::read_to_string(rig.work.join("overflow.txt")).unwrap(),
            "once\n"
        );
        let seen = provider.seen();
        let kinds: Vec<bool> = seen.iter().map(|seen| seen.summary).collect();
        assert_eq!(
            kinds,
            [false, false, false, false, false, true, false],
            "one compact between the overflow and the retry"
        );
        let retry = &seen[6].request;
        assert!(mentions(retry, SUMMARY), "the retry carries the summary");
        assert!(!mentions(retry, "MARKER-OLD"), "the older turn is summarized away");
        assert!(mentions(retry, "MARKER-RECENT"), "recent history stays on the retry");
        assert_eq!(
            results(retry).iter().filter(|(tool, _)| tool == "bash").count(),
            1,
            "the retry keeps the one bash result and asks no second time"
        );
    });
}

#[test]
fn a_second_pi_overflow_fails_without_repeating_a_command() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let older = format!("first task MARKER-OLD {}", "word ".repeat(HALF_KEEP_RECENT));
        let mid = format!("second task MARKER-MID {}", "keep ".repeat(HALF_KEEP_RECENT));
        let recent = format!("third task MARKER-RECENT {}", "stay ".repeat(HALF_KEEP_RECENT));
        let provider = Scripted::new([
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
                input: BELOW,
            },
            Step::Call {
                id: "call-bash",
                tool: "bash",
                arguments: json!({"command": "printf 'once\\n' >> overflow.txt"}),
            },
            Step::Overflow,
            Step::Overflow,
        ]);
        let session = session_with_window(&rig, &provider, WIDE_WINDOW);
        block_on(session.prompt(&older)).expect("the first turn finishes");
        block_on(session.prompt(&mid)).expect("the second turn finishes");
        block_on(session.prompt(&recent)).expect("the third turn finishes");
        let failed = block_on(session.prompt("fourth task MARKER-FOUR"));
        session.close();

        assert!(failed.is_err(), "the second overflow is not retried");
        assert_eq!(
            std::fs::read_to_string(rig.work.join("overflow.txt")).unwrap(),
            "once\n"
        );
        let seen = provider.seen();
        let kinds: Vec<bool> = seen.iter().map(|seen| seen.summary).collect();
        assert_eq!(
            kinds,
            [false, false, false, false, false, true, false],
            "the failed retry is asked once after one compact"
        );
        assert_eq!(
            results(&seen[6].request)
                .iter()
                .filter(|(tool, _)| tool == "bash")
                .count(),
            1,
            "the failed retry still carries the one bash result"
        );
    });
}

#[test]
fn a_pi_turn_compacts_before_the_next_model_call_once_a_reply_is_past_the_reserve() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let older = format!("first task MARKER-OLD {}", "word ".repeat(HALF_KEEP_RECENT));
        let mid = format!("second task MARKER-MID {}", "keep ".repeat(HALF_KEEP_RECENT));
        let recent = format!("third task MARKER-RECENT {}", "stay ".repeat(HALF_KEEP_RECENT));
        let provider = Scripted::new([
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
                input: BELOW,
            },
            Step::CallPast {
                id: "call-bash",
                tool: "bash",
                arguments: json!({"command": "printf 'once\\n' >> overflow.txt"}),
                input: PAST_BEFORE_NEXT,
                prefix: None,
            },
            Step::Answer {
                text: "continued",
                input: BELOW,
            },
        ]);
        let session = session_with_window(&rig, &provider, WIDE_WINDOW);
        block_on(session.prompt(&older)).expect("the first turn finishes");
        block_on(session.prompt(&mid)).expect("the second turn finishes");
        block_on(session.prompt(&recent)).expect("the third turn finishes");
        let fourth = block_on(session.prompt("fourth task MARKER-FOUR")).expect("the fourth turn finishes");
        session.close();

        assert_eq!(fourth.answer, "continued");
        assert_eq!(
            std::fs::read_to_string(rig.work.join("overflow.txt")).unwrap(),
            "once\n"
        );
        let seen = provider.seen();
        let kinds: Vec<bool> = seen.iter().map(|seen| seen.summary).collect();
        assert_eq!(
            kinds,
            [false, false, false, false, true, false],
            "one compact between the past-reserve reply and the next model call"
        );
        let continuation = &seen[5].request;
        assert!(mentions(continuation, SUMMARY), "the continuation carries the summary");
        assert!(
            !mentions(continuation, "MARKER-OLD"),
            "the older turn is summarized away before the next call"
        );
        assert!(
            mentions(continuation, "MARKER-RECENT"),
            "recent history stays on the continuation"
        );
        assert_eq!(
            results(continuation).iter().filter(|(tool, _)| tool == "bash").count(),
            1,
            "the continuation keeps the one bash result and asks no second time"
        );
    });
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
        let system = systems(&seen[0].request).join("\n");
        assert!(system.contains("<project_context>"), "{system}");
        assert!(system.contains(CLAUDE_GUIDANCE.trim()), "{system}");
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
        let system = systems(&seen[0].request).join("\n");
        assert!(system.starts_with(PI_SYSTEM_PROMPT), "{system}");
        assert!(system.contains("<cwd>"), "{system}");
        assert!(!system.contains("<project_context>"), "{system}");
    });
}

enum FirstTurnTrigger {
    PastReserve,
    Overflow,
}

fn check_first_turn_compaction(trigger: FirstTurnTrigger) {
    let rig = rig(&[]);
    let mut steps = Vec::new();
    let window = 200_000;
    let last_input = match trigger {
        FirstTurnTrigger::PastReserve => 185_000,
        FirstTurnTrigger::Overflow => 25_000,
    };
    for (id, marker, letter, input) in [
        ("call-old", "STEP-OLD", "a", 1_000),
        ("call-mid", "STEP-MID", "b", 13_000),
        ("call-recent", "STEP-RECENT", "c", last_input),
    ] {
        // At four characters per token the newest two steps span the 20,000-token retention region.
        let prefix = format!("{marker}\n{}", "turn-0001 synthetic conversation line\n".repeat(1_200));
        steps.push(Step::CallPast {
            id,
            tool: "bash",
            arguments: json!({"command": format!("printf {letter} >> runs.txt; printf result-{letter}")}),
            input,
            prefix: Some(prefix),
        });
    }
    let summary_index = match trigger {
        FirstTurnTrigger::PastReserve => 3,
        FirstTurnTrigger::Overflow => {
            steps.push(Step::Overflow);
            4
        }
    };
    steps.push(Step::Answer {
        text: "continued",
        input: BELOW,
    });
    let provider = Scripted::new(steps);
    let session = session_with_window(&rig, &provider, window);
    let answer = block_on(session.prompt("first task MARKER-ONE")).expect("the first turn recovers");
    session.close();

    assert_eq!(answer.answer, "continued");
    assert_eq!(std::fs::read_to_string(rig.work.join("runs.txt")).unwrap(), "abc");
    let seen = provider.seen();
    assert_eq!(seen.len(), summary_index + 2);
    for (index, call) in seen.iter().enumerate() {
        assert_eq!(call.summary, index == summary_index);
        assert_eq!(call.request.tools.is_empty(), index == summary_index);
    }
    let summary = &seen[summary_index].request;
    let next = &seen[summary_index + 1].request;
    assert!(mentions(summary, "STEP-OLD"));
    assert!(!mentions(next, "STEP-OLD"));
    assert!(mentions(next, SUMMARY));
    for marker in ["STEP-MID", "STEP-RECENT"] {
        assert!(!mentions(summary, marker));
        assert!(mentions(next, marker));
    }
    let mut pairs = Vec::new();
    for message in &next.messages {
        match message {
            Message::Assistant { tool_calls, .. } => {
                pairs.extend(tool_calls.iter().map(|call| (call.id.as_str(), None)));
            }
            Message::ToolResult {
                tool_call_id, content, ..
            } => pairs.push((tool_call_id.as_str(), Some(content.as_str()))),
            _ => {}
        }
    }
    assert_eq!(
        pairs,
        [
            ("call-mid", None),
            ("call-mid", Some("result-b")),
            ("call-recent", None),
            ("call-recent", Some("result-c")),
        ]
    );
}

#[test]
fn a_pi_first_turn_compacts_completed_steps_before_the_next_call() {
    on_big_stack(|| check_first_turn_compaction(FirstTurnTrigger::PastReserve));
}

#[test]
fn a_pi_first_turn_compacts_completed_steps_after_overflow() {
    on_big_stack(|| check_first_turn_compaction(FirstTurnTrigger::Overflow));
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

#[test]
fn pi_prefers_the_workspace_override_and_strips_its_bom() {
    on_big_stack(|| {
        let rig = rig(&[
            ("AGENTS.md", "lower priority"),
            ("AGENTS.override.md", "\u{feff}override rule"),
        ]);
        let provider = Scripted::new([Step::Answer {
            text: "ok",
            input: BELOW,
        }]);
        let session = session(&rig, &provider);
        block_on(session.prompt("hello")).expect("turn");
        session.close();
        let seen = provider.seen();
        let system = systems(&seen[0].request).join("\n");
        assert!(system.contains("override rule"), "{system}");
        assert!(!system.contains("lower priority"), "{system}");
        assert!(!system.contains('\u{feff}'), "{system}");
        assert_eq!(users(&seen[0].request), ["hello"]);
    });
}

#[test]
fn explicit_grants_and_project_trust_control_the_system_message() {
    use trogonai_harness_pi::{pi, pi_instructions, pi_opening};
    use trogonai_harness_style::{InstructionGrant, InstructionTrust, StyleSession};

    on_big_stack(|| {
        for trust in [InstructionTrust::Trusted, InstructionTrust::Untrusted] {
            let rig = rig(&[("AGENTS.md", "child guidance")]);
            let parent = rig.work.parent().unwrap();
            std::fs::write(parent.join("AGENTS.md"), "parent guidance").unwrap();
            let agent = parent.join("agent");
            std::fs::create_dir(&agent).unwrap();
            std::fs::write(agent.join("AGENTS.md"), "agent guidance").unwrap();
            let provider = Scripted::new([Step::Answer {
                text: "ok",
                input: BELOW,
            }]);
            let mut launch = launch(&rig.deps).unwrap();
            let model = launch.cfg.default_model.clone();
            launch.cfg = launch
                .cfg
                .with_stream_provider(provider.clone())
                .with_model_catalog(Arc::new(CatalogWindow { model, window: WINDOW }));
            let opening = rig.deps.open_embedded_session(launch.cfg, launch.credential).unwrap();
            let mut policy = pi_instructions(&launch.workspace);
            policy.grant = InstructionGrant::only(parent);
            policy.trust = trust;
            policy.agent_dir = Some(&agent);
            let sections = pi_opening(&launch.workspace, &[], &[], &[]);
            let session = block_on(StyleSession::start_with_opening(
                &pi(),
                block_on(opening).unwrap(),
                rig.deps.machine.files.clone(),
                &policy,
                &sections,
            ))
            .unwrap();
            block_on(session.prompt("hello")).unwrap();
            session.close();
            let seen = provider.seen();
            let system = systems(&seen[0].request).join("\n");
            let agent = system.find("agent guidance").unwrap();
            if trust == InstructionTrust::Trusted {
                let parent = system.find("parent guidance").unwrap();
                let child = system.find("child guidance").unwrap();
                assert!(agent < parent && parent < child);
            } else {
                assert!(!system.contains("parent guidance"));
                assert!(!system.contains("child guidance"));
            }
            assert_eq!(users(&seen[0].request), ["hello"]);
        }
    });
}

#[test]
fn a_long_pi_read_keeps_the_continuation_in_the_next_request() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let lines: String = (1..=2100).map(|n| format!("line-{n:04}\n")).collect();
        std::fs::write(rig.work.join("long.txt"), lines).unwrap();
        let provider = Scripted::new([
            Step::Call {
                id: "call-read-long",
                tool: "read",
                arguments: json!({"path":"long.txt"}),
            },
            Step::Answer {
                text: "ok",
                input: BELOW,
            },
        ]);
        let session = session(&rig, &provider);
        block_on(session.prompt("read the file")).expect("the turn finishes");
        session.close();

        let seen = provider.seen();
        let returned = results(&seen[1].request);
        let text = returned[0].1;
        assert!(text.starts_with("line-0001\n"), "the model receives the original head");
        assert!(text.contains("line-2000\n"));
        assert!(text.contains("offset=2001"));
        assert!(!text.contains("line-2001\n"));
    });
}

#[test]
fn a_pi_session_shows_empty_reads_and_out_of_range_offsets() {
    on_big_stack(|| {
        let rig = rig(&[]);
        std::fs::write(rig.work.join("empty.txt"), "").unwrap();
        let provider = Scripted::new([
            Step::Call {
                id: "call-read-empty",
                tool: "read",
                arguments: json!({"path":"empty.txt"}),
            },
            Step::Call {
                id: "call-read-offset",
                tool: "read",
                arguments: json!({"path":"empty.txt", "offset":4}),
            },
            Step::Answer {
                text: "ok",
                input: BELOW,
            },
        ]);
        let session = session(&rig, &provider);
        block_on(session.prompt("check the file")).expect("the turn finishes");
        session.close();

        let seen = provider.seen();
        let returned = results(&seen[2].request);
        assert_eq!(returned[0].1, "(no tool output)");
        assert_eq!(returned[1].1, "Offset 4 is beyond end of file (1 lines total)");
    });
}

#[test]
fn a_pi_session_applies_a_batch_of_edits_in_one_call() {
    on_big_stack(|| {
        let rig = rig(&[]);
        std::fs::write(rig.work.join("app.conf"), "port=3000\ndebug=true\n").unwrap();
        let provider = Scripted::new([
            Step::Call {
                id: "call-edit",
                tool: "edit",
                arguments: json!({
                    "path": "app.conf",
                    "edits": [
                        {"oldText": "port=3000", "newText": "port=4000"},
                        {"oldText": "debug=true", "newText": "debug=false"}
                    ]
                }),
            },
            Step::Answer {
                text: "updated",
                input: BELOW,
            },
        ]);
        let session = session(&rig, &provider);
        let reply = block_on(session.prompt("change both settings")).expect("the turn finishes");
        session.close();

        assert_eq!(reply.answer, "updated");
        let seen = provider.seen();
        assert_eq!(seen.len(), 2);
        let returned = results(&seen[1].request);
        assert_eq!(returned[0].0, "edit");
        assert!(
            returned[0].1.contains("Successfully replaced 2 block(s) in app.conf."),
            "{}",
            returned[0].1
        );
        assert_eq!(
            std::fs::read_to_string(rig.work.join("app.conf")).unwrap(),
            "port=4000\ndebug=false\n"
        );
    });
}

#[test]
fn a_reopened_pi_session_continues_the_named_conversation() {
    on_big_stack(|| {
        let rig = rig(&[("AGENTS.md", AGENTS_GUIDANCE)]);
        let provider = Scripted::new([
            Step::Answer {
                text: "remembered answer",
                input: BELOW,
            },
            Step::Answer {
                text: "new answer",
                input: BELOW,
            },
        ]);
        use trogonai_harness_pi::{PiError, STYLE_NAME, reopen};
        use trogonai_harness_style::PromptCommand;

        let store = &rig.deps.profile.store;
        let mut stderr = Vec::new();
        let first =
            PromptCommand::parse(["--print-session-id", "--", "remembered question"].map(String::from)).unwrap();
        let reply = first
            .run(store, STYLE_NAME, &rig.work, &mut stderr, |id| {
                assert!(id.is_none());
                Ok::<_, PiError>(session(&rig, &provider))
            })
            .unwrap();
        assert_eq!(reply.answer, "remembered answer");
        let output = String::from_utf8(stderr).unwrap();
        let id = output
            .strip_prefix("TROGONAI_SESSION_ID=")
            .unwrap()
            .strip_suffix('\n')
            .unwrap();
        let resume = || PromptCommand::parse(["--resume", id, "--", "next question"].map(String::from)).unwrap();
        let mut stderr = Vec::new();
        for (style, work) in [("FreeHand", rig.work.clone()), (STYLE_NAME, rig.work.join("other"))] {
            let rejected = resume().run::<trogonai_harness_cli::entry::embedded::Transport, PiError>(
                store,
                style,
                &work,
                &mut stderr,
                |_| panic!("must reject before opening"),
            );
            assert!(rejected.is_err());
        }

        let mut composed = launch(&rig.deps).unwrap();
        let model = composed.cfg.default_model.clone();
        composed.cfg = composed
            .cfg
            .with_stream_provider(provider.clone())
            .with_model_catalog(Arc::new(CatalogWindow { model, window: WINDOW }));
        let reply = resume()
            .run(store, STYLE_NAME, &rig.work, &mut stderr, |requested| {
                let requested = requested.unwrap();
                assert!(requested.as_str() == id);
                let resumed = reopen(&rig.deps, composed, requested)?;
                assert!(resumed.id() == requested);
                Ok::<_, PiError>(resumed)
            })
            .unwrap();
        assert_eq!(reply.answer, "new answer");
        assert!(stderr.is_empty());

        let seen = provider.seen();
        assert_eq!(seen.len(), 2);
        let request = &seen[1].request;
        assert_eq!(users(request), ["remembered question", "next question"]);
        assert!(mentions(request, "remembered answer"));
        assert_eq!(systems(request).join("\n").matches(AGENTS_GUIDANCE.trim()).count(), 1);
    });
}

#[test]
fn pi_bash_points_at_its_own_session_file() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([
            Step::Call {
                id: "pi-env",
                tool: "bash",
                arguments: json!({"command": r#"test -f "$PI_SESSION_FILE" && printf '%s\n' "$PI_SESSION_ID" "$PI_SESSION_FILE" "$PI_CODING_AGENT""#}),
            },
            Step::Answer {
                text: "ok",
                input: BELOW,
            },
        ]);
        let session = session(&rig, &provider);
        let directory = session.paths().transcript().parent().unwrap();
        let log = directory.join(trogonai_harness_session::log_markers::EVENTS_FILE);
        let expected = format!("{}\n{}\ntrue\n", session.id().as_str(), log.display());
        block_on(session.prompt("Check the session")).unwrap();
        session.close();
        assert_eq!(results(&provider.seen()[1].request)[0].1, expected);
    });
}

#[test]
fn a_pi_follow_up_replays_repaired_arrays_and_keeps_legacy_fields() {
    on_big_stack(|| {
        let rig = rig(&[]);
        std::fs::write(rig.work.join("doc"), "alpha").unwrap();
        let provider = Scripted::new([
            Step::Call {
                id: "first",
                tool: "edit",
                arguments: json!({
                    "edits": r#"[{"oldText":"alpha", "newText":"beta"}]"#, "path": "doc"
                }),
            },
            Step::Call {
                id: "second",
                tool: "edit",
                arguments: json!({
                    "path": "doc", "edits": {"oldText":"beta", "newText":"gamma"}
                }),
            },
            Step::Call {
                id: "third",
                tool: "edit",
                arguments: json!({
                    "path": "doc", "oldText":"gamma", "newText":"delta"
                }),
            },
            Step::Answer {
                text: "done",
                input: BELOW,
            },
        ]);
        let session = session(&rig, &provider);
        block_on(session.prompt("apply the edits")).unwrap();
        session.close();
        let seen = provider.seen();
        let mut args = Vec::new();
        for message in &seen[3].request.messages {
            if let Message::Assistant { tool_calls, .. } = message {
                args.extend(tool_calls.iter().map(|call| call.arguments_json.as_str()));
            }
        }
        assert_eq!(
            args,
            [
                r#"{"edits":[{"oldText":"alpha","newText":"beta"}],"path":"doc"}"#,
                r#"{"path":"doc","edits":[{"oldText":"beta","newText":"gamma"}]}"#,
                r#"{"path":"doc","oldText":"gamma","newText":"delta"}"#,
            ]
        );
        assert_eq!(std::fs::read_to_string(rig.work.join("doc")).unwrap(), "delta");
    });
}
