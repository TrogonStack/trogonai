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
use trogonai_harness_contracts::Tool;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_freehand::{launch, open, reopen, system_prompt};
use trogonai_harness_gateway::{BASE_URL_ENV, request_body};
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host_native::{SystemEntropy, open_profile_parent};
use trogonai_harness_session::title_generation::INSTRUCTIONS_TEXT as TITLE_INSTRUCTIONS;
use trogonai_harness_style::{BashTool, OutputShape, Reply};
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{FinishReason, Message, ModelId, Profile, ProviderUsage, ToolCall, ToolCallId, ToolName};

/// Nothing listens here, so a request that escapes the scripted provider fails
/// at once instead of reaching a real gateway.
const UNREACHABLE_GATEWAY: &str = "http://127.0.0.1:9";
const AGENTS_GUIDANCE: &str = "Run the tests before you finish.\n";
const CLAUDE_GUIDANCE: &str = "Fallback guidance only.\n";
const REFUSAL: &str = "the edited transcript is not a valid conversation";
const REFUSAL_NOTE_START: &str = "The provider refused the request built from the edited transcript";
const STACK_BYTES: usize = 64 * 1024 * 1024;
const TITLE: &str = "Scripted title";
/// How a frame that records an adopted transcript names what it records.
const ADOPTED_FRAME: &str = "\"transcript_adopted\"";

/// What the scripted model does when asked.
enum Step {
    /// Calls `bash` once with this command.
    Bash { id: &'static str, command: String },
    /// Answers in text and makes no call.
    Answer(&'static str),
    /// Refuses the request the way a provider answers 400.
    Refuse,
}

/// One request, as the provider received it.
struct Seen {
    request: ProviderRequest,
    /// The transcript file at the moment the request arrived.
    transcript: Option<Vec<u8>>,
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

fn answer(text: &str) -> Vec<Result<StreamEvent, ProviderError>> {
    vec![
        Ok(StreamEvent::Content(text.to_owned())),
        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: Some(text.to_owned()),
            usage: usage(),
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        }))),
    ]
}

fn is_title_call(request: &ProviderRequest) -> bool {
    matches!(request.messages.first(), Some(Message::System { content }) if content == TITLE_INSTRUCTIONS)
}

fn usage() -> ProviderUsage {
    ProviderUsage {
        input_tokens: Some(1_200),
        output_tokens: Some(30),
        ..ProviderUsage::default()
    }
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
        self.seen.lock().unwrap().push(Seen { request, transcript });
        let Some(step) = self.steps.lock().unwrap().pop_front() else {
            return Err(ProviderError::Malformed("a request beyond the script".to_owned()));
        };
        let events = match step {
            Step::Bash { id, command } => {
                let id = ToolCallId::new(id).unwrap();
                let name = ToolName::from_static("bash");
                let arguments = serde_json::to_string(&serde_json::json!({ "command": command })).unwrap();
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
                        usage: usage(),
                        finish_reason: Some(FinishReason::ToolCalls),
                        ..ProviderCompletion::default()
                    }))),
                ]
            }
            Step::Answer(text) => answer(text),
            Step::Refuse => return Err(ProviderError::BadRequest(REFUSAL.to_owned())),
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

/// The first line of a built-in text, enough to recognize it anywhere.
fn opening(builtin: &str) -> &str {
    builtin.lines().find(|line| !line.trim().is_empty()).unwrap_or(builtin)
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

    let bash = BashTool::new(OutputShape::freehand());
    let expected_prompt = system_prompt(&paths);
    assert!(expected_prompt.contains(&transcript.display().to_string()));
    assert!(expected_prompt.contains(&log.display().to_string()));
    let workspace = rig.work.display().to_string();
    for (index, Seen { request, .. }) in seen.iter().enumerate() {
        assert_eq!(
            request.tools,
            vec![bash.spec().clone()],
            "request {index} offers only bash"
        );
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
                    note.text.starts_with(REFUSAL_NOTE_START),
                    "request {index} carries a note other than the refusal: {}",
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
        assert!(!mentions(request, &workspace), "request {index} names the workspace");
        assert!(
            !mentions(request, CLAUDE_GUIDANCE.trim()),
            "request {index} read CLAUDE.md beside AGENTS.md"
        );
        let block = format!("<instructions source=\"AGENTS.md\">\n{AGENTS_GUIDANCE}</instructions>\n\n");
        assert!(
            first_user(request).starts_with(&block),
            "request {index} opens its first prompt with AGENTS.md"
        );
        let blocks = request
            .messages
            .iter()
            .filter(|message| text(message).contains("<instructions source="))
            .count();
        assert_eq!(
            blocks, 1,
            "request {index} carries the guidance before the first prompt only"
        );
    }

    // The command ran through admission without asking anyone, and its
    // result ends with the exit code.
    let result = bash_result(&seen[1].request).expect("the second request answers the bash call");
    assert!(result.contains("out-1"), "{result}");
    assert!(result.contains("[exit code 3, elapsed "), "{result}");

    // The whole first prompt is still sent in the second turn, laid out by the
    // turn itself.
    assert!(
        mentions(&seen[2].request, &first_prompt),
        "the second turn keeps the first prompt whole"
    );
    assert!(mentions(&seen[5].request, &first_prompt), "the third turn keeps it too");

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
    }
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
        assert_eq!(
            first_user(&seen[0].request),
            format!("<instructions source=\"CLAUDE.md\">\n{CLAUDE_GUIDANCE}</instructions>\n\nhello")
        );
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

    // The last request before the reload, byte for byte as the provider reads
    // it, then what the session recorded after it. A rebuilt tool result keeps
    // its output beside the log where the live one held it in memory, which the
    // provider never sees, so the comparison is on the body sent.
    let carried = &seen[2].request.messages;
    let reloaded = &seen[3].request.messages;
    assert!(reloaded.len() > carried.len(), "{reloaded:?}");
    assert_eq!(
        wire(&seen[3].request, &reloaded[..carried.len()]),
        wire(&seen[3].request, carried),
        "the reload starts from what the last call sent"
    );
    let tail = &reloaded[carried.len()..];
    assert_eq!(tail.len(), 2, "{tail:?}");
    assert!(
        matches!(&tail[0], Message::Assistant { content: Some(text), tool_calls, .. } if text == "done one" && tool_calls.is_empty()),
        "{:?}",
        tail[0]
    );
    assert!(
        matches!(&tail[1], Message::User { content, .. } if content == "second task"),
        "{:?}",
        tail[1]
    );
    assert!(!mentions(&seen[3].request, "MARKER-LONG"), "the reload keeps the edit");
    assert!(
        mentions(&seen[3].request, "echo after"),
        "the reload keeps what followed the edit"
    );
}
