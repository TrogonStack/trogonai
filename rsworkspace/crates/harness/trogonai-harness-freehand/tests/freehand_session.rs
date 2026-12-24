//! FreeHand driven through a real session over a scripted provider: what every
//! request carries, and what the transcript file does between calls.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use tempfile::TempDir;
use trogonai_harness_acp::jsonrpc::{AsyncByteSource, FrameSink};
use trogonai_harness_agent::builtin_prompt::{FINISH_REVIEW, TURN_GUIDANCE, WORKSPACE_SECTION};
use trogonai_harness_agent::prompt_context::DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS;
use trogonai_harness_cli::entry::{AcpStandardStreams, EntryDeps, Machine, ProfileSeams};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_freehand::{launch, open, reopen, system_prompt};
use trogonai_harness_gateway::model_catalog::{CatalogEntry, CatalogFailureError, CatalogRequest, CatalogSource};
use trogonai_harness_gateway::{BASE_URL_ENV, request_body};
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host_native::{SystemEntropy, open_profile_parent};
use trogonai_harness_session::title_generation::INSTRUCTIONS_TEXT as TITLE_INSTRUCTIONS;
use trogonai_harness_style::Reply;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::service_tier::PremiumLatencyCapability;
use trogonai_harness_types::{FinishReason, Message, ModelId, Profile, ProviderUsage, ToolCall, ToolCallId, ToolName};

/// Nothing listens here, so a request that escapes the scripted provider fails
/// at once instead of reaching a real gateway.
const UNREACHABLE_GATEWAY: &str = "http://127.0.0.1:9";
const AGENTS_GUIDANCE: &str = "Run the tests before you finish.\n";
const CLAUDE_GUIDANCE: &str = "Fallback guidance only.\n";
const REFUSAL: &str = "the edited transcript is not a valid conversation";
const REFUSAL_NOTE_START: &str = "The provider refused the request built from the edited transcript";
/// Independent prefix of the model-visible status a completed step appends.
const STATUS_START: &str = "[harness] turn ";
const STACK_BYTES: usize = 64 * 1024 * 1024;
const TITLE: &str = "Scripted title";
/// How a frame that records an adopted transcript names what it records.
const ADOPTED_FRAME: &str = "\"transcript_adopted\"";
/// A window large enough to send a history that is past keep_recent_tokens.
const WIDE_WINDOW: u32 = 80_000;
/// The input a turn's last request reports below a wide window less the reserve.
const BELOW: u64 = 1_500;
/// The input a turn reports past a wide window less the reserve.
const PAST_WIDE: u64 = 70_000;
/// Past the wide-window reserve, and still inside the input the next request
/// can send after that usage is known.
const PAST_BEFORE_NEXT: u64 = 64_000;
/// What every request the harness makes to summarize history ends its source with.
const SUMMARY_REQUEST_MARKER: &str = "END OF HISTORICAL TRANSCRIPT.";
/// Enough four-letter words that two turns together pass FreeHand's keep-recent region.
const HALF_KEEP_RECENT: usize = 12_000;
const SUMMARY: &str = "The user asked for MEMORY-OF-TASKS one and two; a notes file was written and edited.";

/// What the scripted model does when asked.
enum Step {
    /// Calls `bash` once with this command.
    Bash {
        id: &'static str,
        command: String,
    },
    /// Calls `bash` once and reports this much input.
    BashPast {
        id: &'static str,
        command: String,
        input: u64,
    },
    /// Writes a long assistant message before calling the tool.
    LongBash {
        id: &'static str,
        input: u64,
    },
    /// Answers in text and makes no call.
    Answer(&'static str),
    Cutoff(&'static str),
    /// Answers in text, reporting this much input.
    AnswerPast {
        text: &'static str,
        input: u64,
    },
    /// Refuses the request as too long for the window.
    Overflow,
    /// Refuses the request the way a provider answers 400.
    Refuse,
    /// Fails the way a provider answers 503, which the launch retries.
    Unavailable,
}

/// One request, as the provider received it.
struct Seen {
    request: ProviderRequest,
    /// The transcript file at the moment the request arrived.
    transcript: Option<Vec<u8>>,
    /// Whether it asked for a summary of older history rather than a turn.
    summary: bool,
}

#[derive(Default)]
struct Scripted {
    steps: Mutex<VecDeque<Step>>,
    seen: Mutex<Vec<Seen>>,
    /// Any call that names the session beside the conversation, which the
    /// profile's `session_titles` setting would make and FreeHand turns off.
    /// Such a call runs on its own thread, so it is answered here and never
    /// takes a scripted step.
    titles: Mutex<Vec<ProviderRequest>>,
    transcript: Mutex<Option<PathBuf>>,
}

impl Scripted {
    fn new(steps: impl IntoIterator<Item = Step>) -> Arc<Self> {
        Arc::new(Self {
            steps: Mutex::new(steps.into_iter().collect()),
            ..Self::default()
        })
    }

    fn watch(&self, transcript: &Path) {
        *self.transcript.lock().unwrap() = Some(transcript.to_path_buf());
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Vec<Seen>> {
        self.seen.lock().unwrap()
    }

    fn titles(&self) -> std::sync::MutexGuard<'_, Vec<ProviderRequest>> {
        self.titles.lock().unwrap()
    }
}

fn bash(
    id: &'static str,
    command: String,
    input: u64,
    prefix: Option<String>,
) -> Vec<Result<StreamEvent, ProviderError>> {
    let id = ToolCallId::new(id).unwrap();
    let name = ToolName::from_static("bash");
    let arguments = serde_json::to_string(&serde_json::json!({
        "command": command,
        "description": "Run the scripted command"
    }))
    .unwrap();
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

fn answer(text: &str) -> Vec<Result<StreamEvent, ProviderError>> {
    answer_with(text, 1_200)
}

fn answer_with(text: &str, input: u64) -> Vec<Result<StreamEvent, ProviderError>> {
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

fn usage(input: u64) -> ProviderUsage {
    ProviderUsage {
        input_tokens: Some(input),
        output_tokens: Some(30),
        cache_read_tokens: Some(200),
        ..ProviderUsage::default()
    }
}

fn is_summary_request(request: &ProviderRequest) -> bool {
    mentions(request, SUMMARY_REQUEST_MARKER)
}

#[async_trait]
impl StreamProvider for Scripted {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        if is_title_call(&request) {
            self.titles.lock().unwrap().push(request);
            return Ok(Box::pin(futures_util::stream::iter(answer(TITLE))));
        }
        let transcript = self
            .transcript
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|path| std::fs::read(path).ok());
        if is_summary_request(&request) {
            self.seen.lock().unwrap().push(Seen {
                request,
                transcript,
                summary: true,
            });
            return Ok(Box::pin(futures_util::stream::iter(answer_with(SUMMARY, BELOW))));
        }
        self.seen.lock().unwrap().push(Seen {
            request,
            transcript,
            summary: false,
        });
        let Some(step) = self.steps.lock().unwrap().pop_front() else {
            return Err(ProviderError::Malformed("a request beyond the script".to_owned()));
        };
        let events = match step {
            Step::Bash { id, command } => bash(id, command, 1_200, None),
            Step::BashPast { id, command, input } => bash(id, command, input, None),
            Step::LongBash { id, input } => bash(
                id,
                format!("printf {id} >> runs.txt"),
                input,
                Some(format!("Part-{id} {}", "word ".repeat(9_120))),
            ),
            Step::Answer(text) => answer(text),
            Step::Cutoff(text) => vec![
                Ok(StreamEvent::Content(text.into())),
                Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                    content: Some(text.into()),
                    usage: usage(1200),
                    finish_reason: Some(FinishReason::Length),
                    ..ProviderCompletion::default()
                }))),
            ],
            Step::AnswerPast { text, input } => answer_with(text, input),
            Step::Overflow => {
                return Err(ProviderError::BadRequest(
                    "prompt is too long: 90000 tokens > 80000 maximum".to_owned(),
                ));
            }
            Step::Refuse => return Err(ProviderError::BadRequest(REFUSAL.to_owned())),
            Step::Unavailable => {
                return Err(ProviderError::Upstream {
                    status: 503,
                    message: "try again".to_owned(),
                });
            }
        };
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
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
        Err("FreeHand reads no standard input".to_owned())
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
        Arc::new(
            MapEnvironment::new()
                .with(BASE_URL_ENV, UNREACHABLE_GATEWAY)
                .with("USER", "fixture")
                .with("SHELL", "/bin/fish"),
        ),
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

fn request_text(request: &ProviderRequest) -> String {
    request.messages.iter().map(text).collect::<Vec<_>>().join("\n")
}

fn trusted_notes(request: &ProviderRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .filter(|m| !matches!(m, Message::System { .. }))
        .enumerate()
        .filter_map(|(index, message)| {
            request
                .options
                .provider
                .statuses
                .text_at(index, &text(message))
                .map(str::to_owned)
        })
        .collect()
}

fn status_count(request: &ProviderRequest) -> usize {
    request_text(request).matches(STATUS_START).count()
}

fn body(request: &ProviderRequest) -> String {
    request_body(request).unwrap()
}

fn first_user(request: &ProviderRequest) -> &str {
    request
        .messages
        .iter()
        .find_map(|message| match message {
            Message::User { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .expect("every request carries a prompt")
}

fn bash_result(request: &ProviderRequest) -> Option<&str> {
    request.messages.iter().find_map(|message| match message {
        Message::ToolResult { content, .. } => Some(content.as_str()),
        _ => None,
    })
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

/// A host-held catalog naming the session's model with a chosen window.
struct CatalogWindow {
    model: ModelId,
    window: u32,
    output: u32,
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
            max_tokens: self.output,
            web_search_price: None,
        }])
    }
}

fn session_with_window(
    rig: &Rig,
    provider: &Arc<Scripted>,
    window: u32,
) -> trogonai_harness_style::StyleSession<trogonai_harness_cli::entry::embedded::Transport> {
    session_with_limits(rig, provider, window, 0)
}

fn session_with_limits(
    rig: &Rig,
    provider: &Arc<Scripted>,
    window: u32,
    output: u32,
) -> trogonai_harness_style::StyleSession<trogonai_harness_cli::entry::embedded::Transport> {
    let mut composed = launch(&rig.deps).unwrap();
    let model = composed.cfg.default_model.clone();
    composed.cfg = composed
        .cfg
        .with_stream_provider(provider.clone())
        .with_model_catalog(Arc::new(CatalogWindow { model, window, output }));
    open(&rig.deps, composed).unwrap()
}

#[test]
fn freehand_bash_saves_recoverable_output_in_its_session() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([
            Step::Bash {
                id: "save-output",
                command: "printf '%040100d' 1".to_owned(),
            },
            Step::Bash {
                id: "recover-output",
                command: r#"printf '%s\n' "$FREEHAND_SESSION"; wc -c < "$FREEHAND_SESSION"/.bash-output/*.txt"#
                    .to_owned(),
            },
            Step::Answer("ok"),
        ]);
        let session = session_with_window(&rig, &provider, WIDE_WINDOW);
        let directory = session.paths().transcript().parent().unwrap().to_path_buf();
        block_on(session.prompt("Save and recover the output")).unwrap();
        session.close();
        assert!(!rig.work.join(".bash-output").exists());
        let seen = provider.seen();
        let saved = bash_result(&seen[1].request)
            .unwrap()
            .split_once("; full output: ")
            .unwrap()
            .1;
        let path = std::path::Path::new(saved.split_once(']').unwrap().0);
        assert!(path.starts_with(directory.join(".bash-output")));
        let expected = format!("$ printf '%040100d' 1\n{:040100}", 1);
        let contents = std::fs::read_to_string(path).unwrap();
        assert!(
            contents.starts_with("$ printf '%040100d' 1\n"),
            "missing command in the private log"
        );
        assert_eq!(contents, expected);
        assert!(!bash_result(&seen[1].request).unwrap().contains("printf"));
        let recovered = results(&seen[2].request)[1].1;
        let mut lines = recovered.lines();
        assert_eq!(lines.next().unwrap(), directory.to_string_lossy());
        assert_eq!(lines.next().unwrap().trim(), expected.len().to_string());
    });
}

#[test]
fn a_freehand_session_sends_only_its_own_prompt_tool_and_editable_history() {
    on_big_stack(freehand_session);
}

#[allow(clippy::too_many_lines)]
fn freehand_session() {
    let rig = rig(&[("AGENTS.md", AGENTS_GUIDANCE), ("CLAUDE.md", CLAUDE_GUIDANCE)]);
    let provider = Scripted::new([
        Step::Bash {
            id: "call-1",
            command: "printf 'out-1'; exit 3".to_owned(),
        },
        Step::Answer("done one"),
        Step::Bash {
            id: "call-2",
            command: "sh edit.sh".to_owned(),
        },
        Step::Refuse,
        Step::Answer("done two"),
        Step::Answer("done three"),
    ]);
    let mut composed = launch(&rig.deps).unwrap();
    composed.cfg = composed.cfg.with_stream_provider(provider.clone());
    let session = open(&rig.deps, composed).unwrap();
    let transcript = session.paths().transcript().to_path_buf();
    let log = session.paths().log().to_path_buf();
    provider.watch(&transcript);
    // The edit the model makes in the second turn, kept out of the command so
    // the command itself names neither marker.
    std::fs::write(
        rig.work.join("edit.sh"),
        format!(
            "cp '{t}' '{t}.before' && sed 's/MARKER-TWO/MARKER-BAD/' '{t}' > '{t}.tmp' && mv '{t}.tmp' '{t}'\n",
            t = transcript.display()
        ),
    )
    .unwrap();

    // More history than a shedding session would keep for a model whose window
    // is unknown, which is what an offline catalog leaves this one with.
    let filler = "history ".repeat(DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS);
    let first_prompt = format!("first task MARKER-ONE {filler}");
    let first: Reply = block_on(session.prompt(&first_prompt)).expect("the first turn finishes");
    let second: Reply = block_on(session.prompt("second task MARKER-TWO")).expect("the second turn finishes");
    let written = std::fs::read_to_string(&transcript).unwrap();
    assert!(written.contains("done one"), "the transcript holds the first answer");
    std::fs::write(&transcript, written.replace("done one", "EDITED-ONE")).unwrap();
    let third: Reply = block_on(session.prompt("third task")).expect("the third turn finishes");
    let paths = session.paths().clone();
    session.close();

    assert_eq!(first.answer, "done one");
    assert_eq!(second.answer, "done two");
    assert_eq!(third.answer, "done three");

    // The profile's `session_titles` setting is on by default, and still no
    // call beside the conversation names the session.
    assert!(provider.titles().is_empty(), "no call names the session");

    let seen = provider.seen();
    assert_eq!(seen.len(), 6, "one request per scripted step, and no compaction call");

    let bash = &seen[0].request.tools[0];
    assert_eq!(bash.name.as_str(), "bash");
    assert!(bash.description.contains("as fixture in the workdir"));
    assert_eq!(
        bash.input_schema["required"],
        serde_json::json!(["command", "description"])
    );
    let expected_prompt = system_prompt(&paths);
    assert!(expected_prompt.contains(&transcript.display().to_string()));
    assert!(!expected_prompt.contains(&log.display().to_string()));
    assert!(expected_prompt.ends_with('\n'));
    let workspace = rig.work.display().to_string();
    for (index, Seen { request, .. }) in seen.iter().enumerate() {
        assert_eq!(request.tools, vec![bash.clone()], "request {index} offers only bash");
        assert!(
            request.selected_dynamic.is_empty(),
            "request {index} offers no MCP tool"
        );
        let systems: Vec<&str> = request
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::System { content } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            systems,
            vec![expected_prompt.as_str()],
            "request {index} system messages"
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
                        | Message::ExternalObservation { .. }
                        | Message::PermissionFeedback { .. }
                ),
                "request {index} carries runtime context: {message:?}"
            );
            if let Message::ContextNote { note } = message {
                assert!(
                    note.text.starts_with(REFUSAL_NOTE_START) || note.text.starts_with(STATUS_START),
                    "request {index} carries a note other than the refusal or step status: {}",
                    note.text
                );
            }
        }
        for builtin in [TURN_GUIDANCE, FINISH_REVIEW, WORKSPACE_SECTION] {
            assert!(
                !mentions(request, opening(builtin)),
                "request {index} carries built-in guidance: {}",
                opening(builtin)
            );
        }
        assert!(
            first_user(request).contains(&format!("cwd: {workspace}")),
            "request {index} names the working directory"
        );
        assert!(
            !mentions(request, CLAUDE_GUIDANCE.trim()),
            "request {index} read CLAUDE.md beside AGENTS.md"
        );
        let first = first_user(request);
        assert!(first.contains("\nshell: fish (commands run in bash -lc)\ndate: "));
        assert!(first.contains("\nos: "));
        assert!(
            first.starts_with("<context>"),
            "request {index} opens its first prompt with context"
        );
        assert!(
            first.contains(AGENTS_GUIDANCE.trim()),
            "request {index} opens its first prompt with AGENTS.md"
        );
        let blocks = request
            .messages
            .iter()
            .filter(|message| text(message).contains("<context>"))
            .count();
        assert_eq!(
            blocks, 1,
            "request {index} carries the opening before the first prompt only"
        );
    }

    // The command ran through admission without asking anyone, and its
    // result ends with the exit code.
    let result = bash_result(&seen[1].request).expect("the second request answers the bash call");
    assert!(result.contains("out-1"), "{result}");
    assert!(result.contains("[exit 3,"), "{result}");
    assert_eq!(status_count(&seen[0].request), 0, "the first request has no prior step");
    assert!(
        status_count(&seen[1].request) >= 1,
        "the next request carries the completed step's status: {}",
        request_text(&seen[1].request)
    );
    assert!(
        body(&seen[1].request).contains(STATUS_START),
        "the serialized next request carries the status"
    );

    let opening_task = first_user(&seen[0].request);
    assert!(opening_task.ends_with(&format!("{}\n", first_prompt.trim())));
    for index in [2, 5] {
        assert!(
            first_user(&seen[index].request) == opening_task,
            "request {index} must preserve the complete opening task"
        );
    }

    // The model's edit reached the next request, and the refusal put both the
    // file and the request back.
    let edited = &seen[3];
    assert!(mentions(&edited.request, "MARKER-BAD"));
    assert!(!mentions(&edited.request, "MARKER-TWO"));
    let before = std::fs::read(format!("{}.before", transcript.display())).unwrap();
    assert_ne!(edited.transcript.as_deref(), Some(before.as_slice()));
    let restored = &seen[4];
    assert!(!mentions(&restored.request, "MARKER-BAD"));
    assert!(mentions(&restored.request, "MARKER-TWO"));
    assert!(mentions(&restored.request, REFUSAL_NOTE_START));
    assert!(mentions(&restored.request, REFUSAL));
    assert_eq!(restored.transcript.as_deref(), Some(before.as_slice()));

    // An edit made between turns is what the next request is built from.
    assert!(mentions(&seen[5].request, "EDITED-ONE"));
    assert!(!mentions(&seen[5].request, "done one"));

    // Every answered call left a line in the log and showed it as a notice;
    // the refused one left none.
    let logged = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = logged.lines().collect();
    assert_eq!(lines.len(), 5, "{logged}");
    let notices: Vec<&String> = first
        .notices
        .iter()
        .chain(&second.notices)
        .chain(&third.notices)
        .collect();
    for line in &lines {
        assert!(
            notices.iter().any(|notice| notice.as_str() == *line),
            "{line} was not shown"
        );
        assert!(
            !line.starts_with(STATUS_START),
            "the host notice reused the model-visible status: {line}"
        );
    }
    for notice in &notices {
        assert!(
            !notice.contains(STATUS_START),
            "a UI notice carried the model-visible status: {notice}"
        );
    }
}

#[test]
fn a_refusal_after_an_accepted_edit_does_not_retry_or_rewrite_the_transcript() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([Step::Answer("first reply"), Step::Answer("accepted"), Step::Refuse]);
        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = open(&rig.deps, composed).unwrap();
        let path = session.paths().transcript().to_path_buf();
        provider.watch(&path);

        block_on(session.prompt("original task")).unwrap();
        let original = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, original.replace("original task", "edited task")).unwrap();
        let reply = block_on(session.prompt("accept this edit")).unwrap();
        assert_eq!(reply.answer, "accepted");
        let accepted = std::fs::read(&path).unwrap();

        let refused = block_on(session.prompt("continue without editing"));
        session.close();
        assert!(refused.is_err());
        let seen = provider.seen();
        assert_eq!(seen.len(), 3, "unchanged history must not trigger a restore request");
        assert!(first_user(&seen[1].request).contains("edited task"));
        assert!(first_user(&seen[2].request).contains("edited task"));
        assert!(!first_user(&seen[1].request).contains("original task"));
        assert!(mentions(&seen[2].request, "accepted"));
        assert_eq!(seen[2].transcript.as_deref(), Some(accepted.as_slice()));
        assert_eq!(std::fs::read(path).unwrap(), accepted);
    });
}

#[test]
fn a_workspace_without_agents_md_gets_claude_md() {
    on_big_stack(|| {
        let rig = rig(&[("CLAUDE.md", CLAUDE_GUIDANCE)]);
        let provider = Scripted::new([Step::Answer("ok")]);
        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = open(&rig.deps, composed).unwrap();
        let reply = block_on(session.prompt("hello")).expect("the turn finishes");
        session.close();

        assert_eq!(reply.answer, "ok");
        let seen = provider.seen();
        assert_eq!(seen.len(), 1);
        let first = first_user(&seen[0].request);
        assert!(first.starts_with("<context>"), "{first}");
        assert!(first.contains(CLAUDE_GUIDANCE.trim()), "{first}");
        assert!(first.ends_with("hello\n"), "{first}");
    });
}

/// Every frame under `directory` that records an adopted transcript.
fn adopted_frames(directory: &Path) -> usize {
    let mut found = 0;
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found += adopted_frames(&path);
        } else if let Ok(content) = std::fs::read(&path) {
            found += String::from_utf8_lossy(&content).matches(ADOPTED_FRAME).count();
        }
    }
    found
}

/// The body the gateway would send for `messages`, everything else taken from `request`.
fn wire(request: &ProviderRequest, messages: &[Message]) -> String {
    let mut sent = request.clone();
    sent.messages = messages.to_vec();
    request_body(&sent).unwrap()
}

#[test]
fn a_reopened_session_sends_the_edited_conversation_and_what_followed_it() {
    on_big_stack(freehand_reload);
}

fn freehand_reload() {
    let rig = rig(&[]);
    let provider = Scripted::new([
        Step::Bash {
            id: "call-1",
            command: "sh edit.sh".to_owned(),
        },
        Step::Bash {
            id: "call-2",
            command: "echo after".to_owned(),
        },
        Step::Answer("done one"),
        Step::Answer("done two"),
    ]);
    let mut composed = launch(&rig.deps).unwrap();
    composed.cfg = composed.cfg.with_stream_provider(provider.clone());
    let session = open(&rig.deps, composed).unwrap();
    let id = session.id().clone();
    let transcript = session.paths().transcript().to_path_buf();
    let directory = transcript.parent().unwrap().to_path_buf();
    provider.watch(&transcript);
    std::fs::write(
        rig.work.join("edit.sh"),
        format!(
            "sed 's/MARKER-LONG/MARKER-SHORT/' '{t}' > '{t}.tmp' && mv '{t}.tmp' '{t}'\n",
            t = transcript.display()
        ),
    )
    .unwrap();

    let first: Reply = block_on(session.prompt("first task MARKER-LONG")).expect("the first turn finishes");
    session.close();
    assert_eq!(first.answer, "done one");
    // Only the edit the provider accepted is kept; carrying it forward to the
    // next call sends what the session would replay, so it keeps nothing new.
    assert_eq!(adopted_frames(&directory), 1, "one adoption is recorded");

    // Nothing but the session's own log is left to rebuild the conversation from.
    std::fs::remove_file(&transcript).unwrap();
    let mut composed = launch(&rig.deps).unwrap();
    composed.cfg = composed.cfg.with_stream_provider(provider.clone());
    let session = reopen(&rig.deps, composed, &id).unwrap();
    let second: Reply = block_on(session.prompt("second task")).expect("the turn after the reload finishes");
    session.close();
    assert_eq!(second.answer, "done two");
    assert_eq!(adopted_frames(&directory), 1, "the reload adopts nothing new");

    let seen = provider.seen();
    assert_eq!(seen.len(), 4, "one request per scripted step");
    let edited = &seen[1].request;
    assert!(mentions(edited, "MARKER-SHORT"), "the edit reached the provider");
    assert!(!mentions(edited, "MARKER-LONG"));

    // Compare the serialized prefix because replayed tools may store their output separately.
    let carried = &seen[2].request.messages;
    let reloaded = &seen[3].request.messages;
    assert!(reloaded.len() > carried.len(), "{reloaded:?}");
    assert_eq!(
        wire(&seen[3].request, &reloaded[..carried.len()]),
        wire(&seen[3].request, carried),
        "a final status must not rewrite a result the provider already saw"
    );
    let tail = &reloaded[carried.len()..];
    assert_eq!(tail.len(), 3, "{tail:?}");
    assert!(
        matches!(&tail[0], Message::Assistant { content: Some(text), tool_calls, .. } if text == "done one" && tool_calls.is_empty()),
        "{:?}",
        tail[0]
    );
    assert!(text(&tail[1]).contains("[harness] turn 3 "), "{:?}", tail[1]);
    assert_eq!(status_count(&seen[3].request), 3);
    assert!(
        matches!(&tail[2], Message::User { content, .. } if content == "second task"),
        "{:?}",
        tail[2]
    );
    assert!(!mentions(&seen[3].request, "MARKER-LONG"), "the reload keeps the edit");
    assert!(
        mentions(&seen[3].request, "echo after"),
        "the reload keeps what followed the edit"
    );
}

struct ReasoningModel {
    model: ModelId,
}

#[async_trait]
impl CatalogSource for ReasoningModel {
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
            context_window: 200_000,
            max_tokens: 0,
            web_search_price: None,
        }])
    }
}

#[test]
fn freehand_serializes_high_effort_only_when_the_model_supports_it() {
    on_big_stack(|| {
        for supported in [false, true] {
            let rig = rig(&[]);
            let provider = Scripted::new([Step::Answer("done")]);
            let mut composed = launch(&rig.deps).unwrap();
            composed.cfg = composed.cfg.with_stream_provider(provider.clone());
            if supported {
                let model = composed.cfg.default_model.clone();
                composed.cfg = composed.cfg.with_model_catalog(Arc::new(ReasoningModel { model }));
            }
            let session = open(&rig.deps, composed).unwrap();
            block_on(session.prompt("hello")).unwrap();
            session.close();
            let seen = provider.seen();
            let request = &seen[0].request;
            let body: serde_json::Value = serde_json::from_str(&request_body(request).unwrap()).unwrap();
            if supported {
                assert_eq!(body["reasoning"], "high");
            } else {
                assert!(body.get("reasoning").is_none());
            }
        }
    });
}

#[test]
fn the_next_request_carries_cumulative_status_apart_from_the_host_notice() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([
            Step::Bash {
                id: "call-1",
                command: "printf ready".to_owned(),
            },
            Step::Answer("done"),
            Step::Answer("later"),
        ]);
        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = open(&rig.deps, composed).unwrap();
        let first = block_on(session.prompt("work")).unwrap();
        let second = block_on(session.prompt("continue")).unwrap();
        session.close();

        let seen = provider.seen();
        assert_eq!(seen.len(), 3);
        assert_eq!(status_count(&seen[0].request), 0);
        let last = seen[1].request.messages.last().unwrap();
        assert!(text(last).contains("[harness] turn 1 "));
        let options = &seen[1].request.options.provider;
        // This fixture uses the ordinary gateway. Only configured Responses
        // routes may change the wire role.
        assert!(!options.responses.developer_status);
        let position = seen[1]
            .request
            .messages
            .iter()
            .filter(|item| !matches!(item, Message::System { .. }))
            .count()
            - 1;
        let status = options.statuses.text_at(position, &text(last)).expect("trusted status");
        assert!(status.starts_with("[harness] turn 1 | context 1,200 tokens | total in 1,200 (cached 200) out 30 | "));
        assert!(!bash_result(&seen[1].request).unwrap().contains(STATUS_START));
        let after_bash = request_text(&seen[1].request);
        assert!(after_bash.contains("[harness] turn 1 "), "{after_bash}");
        assert!(after_bash.contains("context 1,200 tokens"), "{after_bash}");
        assert!(after_bash.contains("total in 1,200"), "{after_bash}");
        assert!(after_bash.contains("cached 200"), "{after_bash}");
        assert!(after_bash.contains("out 30"), "{after_bash}");
        assert!(after_bash.contains("min"), "{after_bash}");
        assert_eq!(status_count(&seen[1].request), 1, "{after_bash}");
        let after_answer = request_text(&seen[2].request);
        assert!(after_answer.contains("[harness] turn 1 "), "{after_answer}");
        assert!(after_answer.contains("[harness] turn 2 "), "{after_answer}");
        assert!(after_answer.contains("total in 2,400"), "{after_answer}");
        assert!(after_answer.contains("out 60"), "{after_answer}");
        assert_eq!(status_count(&seen[2].request), 2, "{after_answer}");
        assert!(body(&seen[1].request).contains("[harness] turn 1 "));
        assert!(body(&seen[2].request).contains("[harness] turn 2 "));
        for notice in first.notices.iter().chain(&second.notices) {
            assert!(
                !notice.contains(STATUS_START),
                "a UI notice carried the model-visible status: {notice}"
            );
            assert!(notice.starts_with("[call "), "{notice}");
        }
        assert_eq!(first.answer, "done");
        assert_eq!(second.answer, "later");
    });
}

#[test]
fn a_retryable_failure_does_not_repeat_the_previous_status() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([
            Step::Bash {
                id: "call-1",
                command: "printf ready".to_owned(),
            },
            Step::Unavailable,
            Step::Answer("done"),
        ]);
        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = open(&rig.deps, composed).unwrap();
        block_on(session.prompt("work")).unwrap();
        session.close();

        let seen = provider.seen();
        assert!(seen.len() >= 3, "the unavailable call was retried");
        assert_eq!(status_count(&seen[1].request), 1, "{}", request_text(&seen[1].request));
        for Seen { request, .. } in seen.iter().skip(1) {
            assert_eq!(
                status_count(request),
                1,
                "a retry added another status: {}",
                request_text(request)
            );
        }
    });
}

#[test]
fn a_refused_edit_rewinds_the_whole_rejected_step() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([
            Step::Bash {
                id: "call-1",
                command: "sh edit.sh".to_owned(),
            },
            Step::Refuse,
            Step::Answer("done"),
        ]);
        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = open(&rig.deps, composed).unwrap();
        let transcript = session.paths().transcript().to_path_buf();
        provider.watch(&transcript);
        std::fs::write(
            rig.work.join("edit.sh"),
            format!(
                "sed 's/MARKER-KEEP/MARKER-DROP/' '{t}' > '{t}.tmp' && mv '{t}.tmp' '{t}'\n",
                t = transcript.display()
            ),
        )
        .unwrap();
        block_on(session.prompt("first task MARKER-KEEP")).unwrap();
        session.close();

        let seen = provider.seen();
        assert_eq!(seen.len(), 3);
        assert_eq!(status_count(&seen[1].request), 1);
        assert!(mentions(&seen[1].request, "MARKER-DROP"));
        let notes = trusted_notes(&seen[1].request);
        assert_eq!(notes.len(), 2);
        assert_eq!(
            notes[0],
            "[harness] loaded your edited transcript.json (1 -> 1 items; the 2 items of the current turn were appended after them)."
        );
        assert!(notes[1].starts_with("[harness] turn 1 |"));
        let restored = request_text(&seen[2].request);
        assert!(!mentions(&seen[2].request, "MARKER-DROP"));
        assert!(mentions(&seen[2].request, "MARKER-KEEP"));
        assert!(mentions(&seen[2].request, REFUSAL_NOTE_START));
        assert_eq!(status_count(&seen[2].request), 0, "{restored}");
        assert!(!restored.contains("loaded your edited transcript"));
        assert!(
            trusted_notes(&seen[2].request).is_empty(),
            "unstructured provider text must stay untrusted"
        );
    });
}

#[test]
fn a_reopened_session_keeps_the_status_the_model_already_saw() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([
            Step::Bash {
                id: "call-1",
                command: "printf ready".to_owned(),
            },
            Step::Answer("done one"),
            Step::Answer("done two"),
        ]);
        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = open(&rig.deps, composed).unwrap();
        let id = session.id().clone();
        block_on(session.prompt("first")).unwrap();
        session.close();

        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = reopen(&rig.deps, composed, &id).unwrap();
        block_on(session.prompt("second")).unwrap();
        session.close();

        let seen = provider.seen();
        assert_eq!(seen.len(), 3);
        let before = request_text(&seen[1].request);
        assert!(before.contains("[harness] turn 1 "), "{before}");
        let after = request_text(&seen[2].request);
        assert!(after.contains("[harness] turn 1 "), "{after}");
        assert!(after.contains("[harness] turn 2 "), "{after}");
        assert!(body(&seen[2].request).contains("[harness] turn 1 "));
        assert!(body(&seen[2].request).contains("[harness] turn 2 "));
    });
}

#[test]
fn a_known_window_is_named_in_the_status() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([
            Step::Bash {
                id: "call-1",
                command: "printf ready".to_owned(),
            },
            Step::Answer("done"),
        ]);
        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let model = composed.cfg.default_model.clone();
        composed.cfg = composed.cfg.with_model_catalog(Arc::new(ReasoningModel { model }));
        let session = open(&rig.deps, composed).unwrap();
        block_on(session.prompt("work")).unwrap();
        session.close();

        let seen = provider.seen();
        let after = request_text(&seen[1].request);
        assert!(after.contains("context 1,200 / 200,000 tokens"), "{after}");
    });
}

#[test]
fn a_freehand_session_falls_back_to_compaction_once_a_known_window_is_past_the_reserve() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let older = format!("first task MARKER-OLD {}", "word ".repeat(HALF_KEEP_RECENT));
        let mid = format!("second task MARKER-MID {}", "keep ".repeat(HALF_KEEP_RECENT));
        let recent = format!("third task MARKER-RECENT {}", "stay ".repeat(HALF_KEEP_RECENT));
        let provider = Scripted::new([
            Step::AnswerPast {
                text: "done one",
                input: BELOW,
            },
            Step::AnswerPast {
                text: "done two",
                input: BELOW,
            },
            Step::AnswerPast {
                text: "done three",
                input: PAST_WIDE,
            },
            Step::AnswerPast {
                text: "done four",
                input: BELOW,
            },
        ]);
        let session = session_with_window(&rig, &provider, WIDE_WINDOW);
        let transcript = session.paths().transcript().to_path_buf();
        provider.watch(&transcript);
        block_on(session.prompt(&older)).expect("the first turn finishes");
        block_on(session.prompt(&mid)).expect("the second turn finishes");
        block_on(session.prompt(&recent)).expect("the third turn finishes");
        let fourth = block_on(session.prompt("fourth task MARKER-FOUR")).expect("the fourth turn finishes");
        let written = std::fs::read_to_string(&transcript).unwrap();
        session.close();

        assert_eq!(fourth.answer, "done four");
        assert!(
            written.contains("done three"),
            "fallback compaction leaves the transcript alone"
        );
        let seen = provider.seen();
        let kinds: Vec<bool> = seen.iter().map(|seen| seen.summary).collect();
        assert_eq!(
            kinds,
            [false, false, false, true, false],
            "one fallback summary after the turn past the reserve"
        );
        let after = &seen[4].request;
        assert!(mentions(after, SUMMARY), "the next turn carries the summary");
        assert!(!mentions(after, "MARKER-OLD"), "the older turn is summarized away");
        assert!(
            mentions(after, "MARKER-MID"),
            "the turn still inside keep_recent_tokens stays"
        );
        assert!(mentions(after, "MARKER-RECENT"), "the recent turn stays whole");
        assert!(mentions(after, "fourth task MARKER-FOUR"));
    });
}

#[test]
fn a_freehand_overflow_compacts_once_and_retries_without_repeating_a_command() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let older = format!("first task MARKER-OLD {}", "word ".repeat(HALF_KEEP_RECENT));
        let mid = format!("second task MARKER-MID {}", "keep ".repeat(HALF_KEEP_RECENT));
        let recent = format!("third task MARKER-RECENT {}", "stay ".repeat(HALF_KEEP_RECENT));
        let provider = Scripted::new([
            Step::AnswerPast {
                text: "done one",
                input: BELOW,
            },
            Step::AnswerPast {
                text: "done two",
                input: BELOW,
            },
            Step::AnswerPast {
                text: "done three",
                input: BELOW,
            },
            Step::Bash {
                id: "call-bash",
                command: "printf 'once\\n' >> overflow.txt".to_owned(),
            },
            Step::Overflow,
            Step::AnswerPast {
                text: "recovered",
                input: BELOW,
            },
        ]);
        let session = session_with_window(&rig, &provider, WIDE_WINDOW);
        let transcript = session.paths().transcript().to_path_buf();
        provider.watch(&transcript);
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
fn a_second_freehand_overflow_fails_without_repeating_a_command() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let older = format!("first task MARKER-OLD {}", "word ".repeat(HALF_KEEP_RECENT));
        let mid = format!("second task MARKER-MID {}", "keep ".repeat(HALF_KEEP_RECENT));
        let recent = format!("third task MARKER-RECENT {}", "stay ".repeat(HALF_KEEP_RECENT));
        let provider = Scripted::new([
            Step::AnswerPast {
                text: "done one",
                input: BELOW,
            },
            Step::AnswerPast {
                text: "done two",
                input: BELOW,
            },
            Step::AnswerPast {
                text: "done three",
                input: BELOW,
            },
            Step::Bash {
                id: "call-bash",
                command: "printf 'once\\n' >> overflow.txt".to_owned(),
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
fn a_freehand_turn_compacts_before_the_next_model_call_once_a_reply_is_past_the_reserve() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let older = format!("first task MARKER-OLD {}", "word ".repeat(HALF_KEEP_RECENT));
        let mid = format!("second task MARKER-MID {}", "keep ".repeat(HALF_KEEP_RECENT));
        let recent = format!("third task MARKER-RECENT {}", "stay ".repeat(HALF_KEEP_RECENT));
        let provider = Scripted::new([
            Step::AnswerPast {
                text: "done one",
                input: BELOW,
            },
            Step::AnswerPast {
                text: "done two",
                input: BELOW,
            },
            Step::AnswerPast {
                text: "done three",
                input: BELOW,
            },
            Step::BashPast {
                id: "call-bash",
                command: "printf 'once\\n' >> overflow.txt".to_owned(),
                input: PAST_BEFORE_NEXT,
            },
            Step::AnswerPast {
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
fn a_freehand_small_window_summarizes_the_task_and_keeps_both_recent_steps() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([
            Step::LongBash { id: "a", input: 1_000 },
            Step::LongBash { id: "b", input: 13_000 },
            Step::Answer("done"),
        ]);
        let session = session_with_limits(&rig, &provider, 32_000, 15_616);
        let result = block_on(session.prompt("ORIGINAL-TASK"));
        session.close();
        let seen = provider.seen();
        assert_eq!(seen.len(), 4, "two steps, one summary and a continuation");
        assert_eq!(result.unwrap().answer, "done");
        assert_eq!(std::fs::read_to_string(rig.work.join("runs.txt")).unwrap(), "ab");
        assert_eq!(seen[0].request.options.max_output_tokens, Some(15_616));
        assert!(!seen[1].summary);
        assert!(seen[2].summary);
        let summary = &seen[2].request;
        assert!(summary.tools.is_empty());
        assert!(mentions(summary, "ORIGINAL-TASK"));
        assert!(!mentions(summary, "Part-a") && !mentions(summary, "Part-b"));
        let next = &seen[3].request;
        assert!(mentions(next, "MEMORY-OF-TASKS"));
        assert!(!mentions(next, "ORIGINAL-TASK"));
        assert!(mentions(next, "Part-a") && mentions(next, "Part-b"));
        assert_eq!(results(next).len(), 2);
        assert!(matches!(next.options.max_output_tokens, Some(1..=15_615)));
    });
}

#[test]
fn empty_reply_retries_then_cutoff_keeps_the_partial_before_continuing() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([Step::Answer(""), Step::Cutoff("Partial answer."), Step::Answer("done")]);
        let session = session_with_window(&rig, &provider, WIDE_WINDOW);
        let reply = block_on(session.prompt("work"));
        session.close();
        let seen = provider.seen();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].request.messages, seen[1].request.messages);
        assert!(
            seen[2]
                .request
                .messages
                .iter()
                .any(|m| matches!(m, Message::Assistant {content: Some(text), ..} if text == "Partial answer."))
        );
        let notes = trusted_notes(&seen[2].request);
        assert_eq!(notes.len(), 2);
        assert_eq!(
            notes[0],
            r#"[harness] the model response was cut off: {"reason": "max_output_tokens"}"#
        );
        assert!(notes[1].starts_with("[harness] turn 2 |"), "{notes:?}");
        assert!(notes[1].contains("total in 2,400"), "{notes:?}");
        assert_eq!(first_user(&seen[2].request), first_user(&seen[0].request));
        assert_eq!(status_count(&seen[2].request), 1);
        assert_eq!(reply.expect("continued turn").answer, "done");
    });
}

#[test]
fn empty_replies_stop_at_three_even_after_a_tool_call() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider = Scripted::new([
            Step::Bash {
                id: "once",
                command: "printf x >> calls".into(),
            },
            Step::Answer(""),
            Step::Answer(""),
            Step::Answer(""),
            Step::Answer("unexpected"),
        ]);
        let session = session_with_window(&rig, &provider, WIDE_WINDOW);
        assert!(block_on(session.prompt("work")).is_err());
        session.close();
        let seen = provider.seen();
        assert_eq!(seen.len(), 4);
        assert_eq!(seen[1].request.messages, seen[3].request.messages);
        assert_eq!(std::fs::read(rig.work.join("calls")).unwrap(), b"x");
    });
}

#[test]
fn identical_completed_tools_can_reach_the_configured_step_limit() {
    on_big_stack(|| {
        let rig = rig(&[]);
        let provider =
            Scripted::new(
                ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"].map(|id| Step::Bash {
                    id,
                    command: "printf ok".into(),
                }),
            );
        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg.run_settings.push_assignment("max_agent_steps=12").unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = open(&rig.deps, composed).unwrap();
        let reply = block_on(session.prompt("work"));
        session.close();
        assert_eq!(provider.seen().len(), 12);
        assert_eq!(reply.unwrap().answer.trim(), "max_turns=12 reached");
    });
}
