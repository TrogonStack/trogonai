//! Conversation and instruction acceptance through the built terminal guest.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream;
use futures_util::task::AtomicWaker;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_contracts::provider::{RequestData, RequestOptions, ToolChoice, ToolSelection, VerifiedImages};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host_native::{BlockingTimer, SystemClock};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_session::durable_state::{DecodeLimits, DurableSessionPreferences};
use trogonai_harness_session::durable_state_codec::decode_state;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{NativeEmbedSessionStore, SessionStore};
use trogonai_harness_types::{ContentHash, ImageAttachment};
use trogonai_harness_types::{FinishReason, Message, ModelId, ProviderCompletion, Role};
use trogonai_harness_wasmtime_host::StoreScope;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::types::TerminalSize;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::terminal::trogonstack::trogonai::terminal_host::{
    Background, Cursor, InputReadiness, Rgb, TerminalError,
};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, NativeSessionBackend,
    NativeTerminalCapability, SessionBackend, run_terminal_with_state,
};
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdinStream, StdoutStream};

const ROOT: &str = "/home/trogonai/workspace";

#[derive(Default)]
struct Answering {
    requests: Mutex<Vec<ProviderRequest>>,
    fail_first: bool,
    chunks: Vec<String>,
    events: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<Result<StreamEvent, ProviderError>>>>,
}

#[async_trait]
impl HostProviderBackend for Answering {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let mut requests = self.requests.lock().expect("provider requests");
        requests.push(request);
        if self.fail_first && requests.len() == 1 {
            return Ok(Box::pin(stream::iter([
                Ok(StreamEvent::Content("preserved partial response".to_owned())),
                Err(ProviderError::Upstream {
                    status: 502,
                    message: "planned provider interruption".to_owned(),
                }),
            ])));
        }
        if let Some(events) = self.events.lock().expect("events").take() {
            return Ok(Box::pin(stream::unfold(events, |mut events| async {
                events.recv().await.map(|event| (event, events))
            })));
        }
        let (answer, mut events) = if self.chunks.is_empty() {
            let answer = format!("remembered answer {}", requests.len());
            (answer.clone(), vec![Ok(StreamEvent::Content(answer))])
        } else {
            (
                self.chunks.concat(),
                self.chunks
                    .iter()
                    .cloned()
                    .map(|chunk| Ok(StreamEvent::Content(chunk)))
                    .collect(),
            )
        };
        events.push(Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: Some(answer),
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        }))));
        Ok(Box::pin(stream::iter(events)))
    }
}

fn workspace() -> WorkspaceInfo {
    WorkspaceInfo {
        root: ROOT.to_owned(),
        cwd: ROOT.to_owned(),
        home: "/home/trogonai".to_owned(),
        git_available: false,
        ephemeral: false,
        permission: CommandPermission::Prompt,
    }
}

fn state(
    stores: HostStores,
    scope: StoreScope,
    provider: Arc<Answering>,
    keys: &Keys,
    screen: &Screen,
    files: Option<MemoryFileSystem>,
) -> HostState {
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace())
        .with_terminal(Arc::new(ScriptedTerminal {
            keys: keys.clone(),
            screen: screen.clone(),
        }));
    let state = HostState::native_with_wasi(stores, capabilities, wasi)
        .with_store_scope(scope)
        .with_provider_service(support::host_provider_service(provider));
    match files {
        None => state,
        Some(files) => {
            let host = Arc::new(memory_host(files));
            let environment: Arc<dyn trogonai_harness_host::Environment> = Arc::new(MapEnvironment::default());
            let provider = Arc::new(trogonai_harness_agent::project_context::DefaultContextProvider::new(
                Arc::clone(&host),
                Arc::clone(&environment),
                Arc::new(Tracer::disabled()),
                TargetOs::Other,
                Some("/home/trogonai".to_owned()),
            ));
            state.with_context_service(provider, PathBuf::from(ROOT), workspace(), host, environment)
        }
    }
}

async fn dialogue(
    stores: HostStores,
    scope: StoreScope,
    provider: Arc<Answering>,
    turns: &[(&str, &str)],
    resume: bool,
    files: Option<MemoryFileSystem>,
) -> anyhow::Result<String> {
    dialogue_with_journal(stores, scope, provider, turns, resume, files, None).await
}

async fn dialogue_with_journal(
    stores: HostStores,
    scope: StoreScope,
    provider: Arc<Answering>,
    turns: &[(&str, &str)],
    resume: bool,
    files: Option<MemoryFileSystem>,
    journal: Option<Arc<trogonai_harness_host::memory::MemoryJournalStore>>,
) -> anyhow::Result<String> {
    let keys = Keys::default();
    let screen = Screen::default();
    let resumed_root = if resume {
        let sessions = stores
            .sessions
            .session_list(&scope)
            .await
            .map_err(|error| anyhow::anyhow!("host fixture session inventory: {error:?}"))?;
        anyhow::ensure!(sessions.len() == 1, "one known fixture session to resume");
        Some(trogonai_harness_types::SessionId::new(sessions[0].id.clone())?)
    } else {
        None
    };
    let mut host = state(stores, scope.clone(), provider, &keys, &screen, files.clone());
    if let Some(root) = resumed_root {
        host.admit_session_root(root.clone())?;
        if let Some(store) = journal {
            let id = trogonai_harness_host::journal::JournalId::new("terminal")?;
            let grant =
                trogonai_harness_wasmtime_host::guest_journal::JournalAuthority::new(scope, root, store, id).await?;
            host.grant_journal_authority(grant);
        }
    }
    drive_dialogue(host, keys, screen, turns, resume, files).await
}

async fn drive_dialogue(
    host: HostState,
    keys: Keys,
    screen: Screen,
    turns: &[(&str, &str)],
    resume: bool,
    files: Option<MemoryFileSystem>,
) -> anyhow::Result<String> {
    let path = support::required_component("trogonai-term.wasm");
    let configuration = if resume {
        br#"{"resume":"last","model":"rust/test1"}"#.to_vec()
    } else {
        br#"{"model":"rust/test1"}"#.to_vec()
    };
    let run = run_terminal_with_state(path, host, Some(configuration));
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        if resume {
            screen.wait_visible(|text| text.contains("remembered answer 1")).await?;
        }
        for (index, (prompt, answer)) in turns.iter().enumerate() {
            keys.press(format!("{prompt}\r").as_bytes());
            screen.wait_for(|text| text.contains(answer)).await?;
            if index == 0
                && let Some(files) = &files
            {
                let _ = files.clone().with_file(
                    format!("{ROOT}/AGENTS.md"),
                    "Use the changed instruction marker RULE_AFTER_EDIT.\n",
                );
            }
        }
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };
    let (ran, person) = tokio::time::timeout(support::HANG_GUARD, async { tokio::join!(run, person) })
        .await
        .map_err(|_| anyhow::anyhow!("terminal dialogue stalled: {}", screen.text()))?;
    person?;
    ran?;
    Ok(screen.text())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn an_isolated_terminal_retains_the_previous_exchange_without_native_stores() -> anyhow::Result<()> {
    let provider = Arc::new(Answering::default());
    let keys = Keys::default();
    let screen = Screen::default();
    let wasi = WasiCtx::builder()
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let terminal = Arc::new(ScriptedTerminal {
        keys: keys.clone(),
        screen: screen.clone(),
    });
    let host = HostState::isolated_terminal(wasi, terminal)
        .with_provider_service(support::host_provider_service(provider.clone()));
    drive_dialogue(
        host,
        keys,
        screen,
        &[
            ("first prompt", "remembered answer 1"),
            ("second prompt", "remembered answer 2"),
        ],
        false,
        None,
    )
    .await?;
    let requests = provider.requests.lock().expect("requests");
    assert_eq!(requests.len(), 2);
    assert_eq!(
        conversation(&requests[1]),
        vec![
            Message::user("first prompt"),
            Message::assistant(Some("remembered answer 1".to_owned()), Vec::new()),
            Message::user("second prompt"),
        ]
    );
    Ok(())
}

fn scope() -> StoreScope {
    StoreScope::isolated(WorkspaceRoot::new(ROOT).expect("workspace root"))
}

fn conversation(request: &ProviderRequest) -> Vec<Message> {
    request
        .messages
        .iter()
        .filter(|message| message.role() != Role::System)
        .cloned()
        .collect()
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn a_built_terminal_keeps_split_words_and_explicit_newlines_contiguous() -> anyhow::Result<()> {
    let provider = Arc::new(Answering {
        chunks: ["micro", "scope", "\n", "second ", "line"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        ..Answering::default()
    });
    let wire = dialogue(
        HostStores::in_memory(),
        scope(),
        provider,
        &[("render split response", "line")],
        false,
        None,
    )
    .await?;
    let mut grid = trogonai_harness_terminal::engine::Grid::new(80, 24)?;
    grid.feed(wire.as_bytes())?;
    let visible = grid_text(&grid);
    assert!(
        visible.contains("microscope\n  second line"),
        "provider chunk boundaries must not insert terminal line breaks: {visible:?}; wire: {wire:?}"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn streaming_terminal_retains_draft_cursor_wrap_resize_and_cancel() -> anyhow::Result<()> {
    let path = support::required_component("trogonai-term.wasm");
    let (send, receive) = tokio::sync::mpsc::unbounded_channel();
    let provider = Arc::new(Answering {
        events: Mutex::new(Some(receive)),
        ..Default::default()
    });
    let keys = Keys::default();
    let screen = Screen::default();
    let host = state(
        HostStores::in_memory(),
        scope(),
        Arc::clone(&provider),
        &keys,
        &screen,
        None,
    );
    let run = run_terminal_with_state(path, host, Some(br#"{"model":"rust/test1"}"#.to_vec()));
    let person = async {
        screen.wait_visible(|text| text.contains('┃')).await?;
        keys.press(b"render staged stream\r");
        send.send(Ok(StreamEvent::Content("micro".to_owned())))?;
        screen.wait_visible(|text| text.contains("micro")).await?;
        assert!(!screen.visible().contains("microscope"));
        let draft = "draft held while streaming abcdefghijklmnopqrstuvwxyz abcdefghijklmnopqrstuvwxyz abcdefghijklmnopqrstuvwxyz END";
        keys.press(draft.as_bytes());
        screen
            .wait_visible(|text| text.replace('\n', "").contains("abcdefghijklmnopqrstuvwxyz END"))
            .await?;
        keys.press(b"\x1b[D\x1b[D\x1b[DX");
        screen
            .wait_visible(|text| text.replace('\n', "").contains("XEND"))
            .await?;
        {
            let grid = screen.grid.lock().expect("grid");
            assert_eq!(
                grid.cell_at(
                    grid.render_snapshot()?.cursor().row + 1,
                    grid.render_snapshot()?.cursor().column + 1
                )
                .map(|cell| cell.codepoint),
                Some('E'),
                "cursor must remain between the inserted X and END"
            );
        }
        screen.resize(&keys, 2, 80);
        send.send(Ok(StreamEvent::Content("scope".to_owned())))?;
        wait_invalid_size_read(&keys, 0).await?;
        screen.resize(&keys, 24, 80);
        screen
            .wait_visible(|text| text.replace('\n', "").contains("XEND") && text.contains("microscope"))
            .await?;
        let before = keys.state.invalid_size_reads.load(Ordering::SeqCst);
        *keys.state.size.lock().expect("terminal size") = Some((24, 0));
        wait_invalid_size_read(&keys, before).await?;
        let before = keys.state.invalid_size_reads.load(Ordering::SeqCst);
        keys.state.size_error.store(true, Ordering::SeqCst);
        wait_invalid_size_read(&keys, before).await?;
        keys.state.size_error.store(false, Ordering::SeqCst);
        screen.resize(&keys, 30, 32);
        screen
            .wait_visible(|text| text.replace('\n', "").contains("XEND") && text.contains("micro"))
            .await?;
        screen.wait_visible(|text| text.contains("microscope")).await?;
        send.send(Ok(StreamEvent::Content("\nsecond ".to_owned())))?;
        screen
            .wait_visible(|text| text.contains("microscope\n  second"))
            .await?;
        send.send(Ok(StreamEvent::Content("line".to_owned())))?;
        screen
            .wait_visible(|text| text.contains("microscope\n  second line"))
            .await?;
        {
            let grid = screen.grid.lock().expect("grid");
            assert_eq!(grid.cols(), 32);
            assert_eq!(grid.rows(), 30);
            assert_eq!(
                grid.cell_at(
                    grid.render_snapshot()?.cursor().row + 1,
                    grid.render_snapshot()?.cursor().column + 1
                )
                .map(|cell| cell.codepoint),
                Some('E'),
                "streaming and resize must preserve the editor cursor"
            );
        }
        keys.press(&[0x03]);
        screen.wait_visible(|text| !text.contains("XEND")).await?;
        keys.press(&[0x03]);
        screen.wait_visible(|text| text.contains("cancelled")).await?;
        screen.wait_visible(|text| text.contains('┃')).await?;
        tokio::time::timeout(support::HANG_GUARD, send.closed()).await?;
        keys.press(b"next turn\r");
        screen.wait_visible(|text| text.contains("remembered answer 2")).await?;
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, person) })
        .await
        .map_err(|_| anyhow::anyhow!("staged terminal stalled: {}", screen.visible()))??;
    assert_eq!(
        *keys.state.raw_mode_changes.lock().expect("raw mode changes"),
        vec![true, false]
    );
    let requests = provider.requests.lock().expect("requests");
    assert_eq!(requests.len(), 2);
    let followup = conversation(&requests[1]);
    let expected = format!(
        "microscope\nsecond line\n\n{}",
        trogonai_harness_session::turn::INTERRUPTED_BEFORE_COMPLETION_OUTPUT
    );
    assert!(
        followup
            .iter()
            .any(|message| message.role() == Role::Assistant && message.content() == Some(expected.as_str())),
        "the next request must retain exact streamed text and its interruption marker: {followup:?}"
    );
    assert_eq!(followup.last(), Some(&Message::user("next turn")));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn clearing_the_terminal_preserves_committed_conversation_and_the_prompt() -> anyhow::Result<()> {
    let path = support::required_component("trogonai-term.wasm");
    let provider = Arc::new(Answering::default());
    let keys = Keys::default();
    let screen = Screen::default();
    let host = state(
        HostStores::in_memory(),
        scope(),
        Arc::clone(&provider),
        &keys,
        &screen,
        None,
    );
    let run = run_terminal_with_state(path, host, Some(br#"{"model":"rust/test1"}"#.to_vec()));
    let person = async {
        screen.wait_visible(|text| text.contains('┃')).await?;
        keys.press(b"retain across clear\r");
        screen.wait_visible(|text| text.contains("remembered answer 1")).await?;
        keys.press(b"/clear\r");
        screen
            .wait_visible(|text| !text.contains("remembered answer 1") && text.contains('┃'))
            .await?;
        keys.press(b"after clear\r");
        screen.wait_visible(|text| text.contains("remembered answer 2")).await?;
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, person) }).await??;
    let requests = provider.requests.lock().expect("requests");
    assert_eq!(requests.len(), 2);
    assert_eq!(
        conversation(&requests[1]),
        vec![
            Message::user("retain across clear"),
            Message::assistant(Some("remembered answer 1".to_owned()), Vec::new()),
            Message::user("after clear")
        ]
    );
    assert_eq!(
        *keys.state.raw_mode_changes.lock().expect("raw mode changes"),
        vec![true, false]
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn a_built_terminal_followup_carries_the_committed_conversation() -> anyhow::Result<()> {
    let provider = Arc::new(Answering::default());
    dialogue(
        HostStores::in_memory(),
        scope(),
        Arc::clone(&provider),
        &[
            ("retain this question", "remembered answer 1"),
            ("continue this conversation", "remembered answer 2"),
        ],
        false,
        None,
    )
    .await?;
    let requests = provider.requests.lock().expect("requests");
    assert_eq!(requests.len(), 2);
    assert_eq!(
        conversation(&requests[1]),
        vec![
            Message::user("retain this question"),
            Message::assistant(Some("remembered answer 1".to_owned()), Vec::new()),
            Message::user("continue this conversation"),
        ]
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn a_granted_terminal_journal_matches_the_resumed_session_across_guest_restarts() -> anyhow::Result<()> {
    let provider = Arc::new(Answering::default());
    let stores = HostStores::in_memory();
    let scope = scope();
    dialogue(
        stores.clone(),
        scope.clone(),
        provider.clone(),
        &[("saved question", "remembered answer 1")],
        false,
        None,
    )
    .await?;
    let journal = Arc::new(trogonai_harness_host::memory::MemoryJournalStore::default());
    for (prompt, answer) in [
        ("second question", "remembered answer 2"),
        ("third question", "remembered answer 3"),
    ] {
        let transcript = dialogue_with_journal(
            stores.clone(),
            scope.new_session(),
            provider.clone(),
            &[(prompt, answer)],
            true,
            None,
            Some(journal.clone()),
        )
        .await?;
        assert!(
            !transcript.contains("request failed"),
            "unexpected refusal {transcript}"
        );
        let sessions = stores
            .sessions
            .session_list(&scope)
            .await
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let saved = stores
            .sessions
            .session_load(&scope, sessions[0].id.clone())
            .await
            .map_err(|error| anyhow::anyhow!("{error:?}"))?
            .expect("saved session");
        let (durable, _, _) =
            trogonai_harness_session::session_envelope::decode_session_envelope(std::str::from_utf8(&saved.value)?);
        let state = trogonai_harness_session::durable_state_codec::decode_state(&durable, Default::default())?;
        let recorded = trogonai_harness_agent::portable_journal::Journal::open(
            journal.clone(),
            trogonai_harness_host::journal::JournalId::new("terminal")?,
        )
        .await?;
        assert_eq!(recorded.state().history(), state.history.turns());
    }
    let reopened = trogonai_harness_agent::portable_journal::Journal::open(
        journal,
        trogonai_harness_host::journal::JournalId::new("terminal")?,
    )
    .await?;
    let prompts = reopened
        .state()
        .history()
        .iter()
        .map(|turn| turn.user().unwrap().text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(prompts, ["saved question", "second question", "third question"]);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn a_fresh_terminal_guest_resumes_the_same_stored_conversation() -> anyhow::Result<()> {
    let provider = Arc::new(Answering::default());
    let stores = HostStores::in_memory();
    let scope = scope();
    dialogue(
        stores.clone(),
        scope.clone(),
        Arc::clone(&provider),
        &[("saved question", "remembered answer 1")],
        false,
        None,
    )
    .await?;
    let reopened = dialogue(
        stores,
        scope.new_session(),
        Arc::clone(&provider),
        &[("question after restart", "remembered answer 2")],
        true,
        None,
    )
    .await?;
    let requests = provider.requests.lock().expect("requests");
    assert_eq!(requests.len(), 2);
    assert_eq!(
        conversation(&requests[1]),
        vec![
            Message::user("saved question"),
            Message::assistant(Some("remembered answer 1".to_owned()), Vec::new()),
            Message::user("question after restart"),
        ]
    );
    assert!(
        reopened.contains("saved question"),
        "the saved transcript must be repainted"
    );
    assert!(
        reopened.contains("remembered answer 1"),
        "the saved answer must be repainted"
    );
    Ok(())
}

struct DiskSessionHome(PathBuf);

impl DiskSessionHome {
    fn new() -> anyhow::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "trogonai-terminal-resume-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&path)?;
        let mut home = Self(path);
        home.0 = home.0.canonicalize()?;
        Ok(home)
    }
}

impl Drop for DiskSessionHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug)]
struct DiskSessionMigration;

#[async_trait]
impl MigrationSettings for DiskSessionMigration {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences::new(ModelId::new("rust/test1").expect("model"))
    }
}

async fn disk_session_backend(home: &Path) -> anyhow::Result<Arc<NativeSessionBackend>> {
    let directory = trogonai_harness_host_native::open_private_dir(home)?;
    let root = SessionsRoot::from_home(directory.as_ref(), home, OpenMode::Writable).await?;
    Ok(Arc::new(NativeSessionBackend::new(NativeEmbedSessionStore::new(
        SessionStore::new(
            root,
            WorkspaceRoot::new(ROOT).expect("workspace root"),
            Arc::new(DiskSessionMigration),
        ),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
        Arc::new(Tracer::disabled()),
    ))))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn a_fresh_terminal_guest_resumes_after_reopening_native_disk_storage() -> anyhow::Result<()> {
    let home = DiskSessionHome::new()?;
    let provider = Arc::new(Answering::default());
    let scope = scope();
    dialogue(
        HostStores::in_memory().with_sessions(disk_session_backend(&home.0).await?),
        scope.clone(),
        Arc::clone(&provider),
        &[("saved question", "remembered answer 1")],
        false,
        None,
    )
    .await?;
    let reopened = dialogue(
        HostStores::in_memory().with_sessions(disk_session_backend(&home.0).await?),
        scope.new_session(),
        Arc::clone(&provider),
        &[("question after restart", "remembered answer 2")],
        true,
        None,
    )
    .await?;
    {
        let requests = provider.requests.lock().expect("requests");
        assert_eq!(requests.len(), 2);
        assert_eq!(conversation(&requests[0]), vec![Message::user("saved question")]);
        assert_eq!(
            conversation(&requests[1]),
            vec![
                Message::user("saved question"),
                Message::assistant(Some("remembered answer 1".to_owned()), Vec::new()),
                Message::user("question after restart"),
            ]
        );
    }
    assert!(reopened.contains("saved question"));
    assert!(reopened.contains("remembered answer 1"));
    let backend = disk_session_backend(&home.0).await?;
    let sessions = backend
        .session_list(&scope)
        .await
        .map_err(|error| anyhow::anyhow!("list persisted sessions: {error:?}"))?;
    assert_eq!(sessions.len(), 1);
    let stored = backend
        .session_load(&scope, sessions[0].id.clone())
        .await
        .map_err(|error| anyhow::anyhow!("load persisted session: {error:?}"))?
        .expect("the resumed session remains persisted");
    let state = decode_state(std::str::from_utf8(&stored.value)?, DecodeLimits::default())?;
    assert_eq!(state.history.len(), 2);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_provider_instructions_refresh_after_a_workspace_rule_changes() -> anyhow::Result<()> {
    let provider = Arc::new(Answering::default());
    let files = MemoryFileSystem::new().with_file(
        format!("{ROOT}/AGENTS.md"),
        "Use the original instruction marker RULE_BEFORE_EDIT.\n",
    );
    dialogue(
        HostStores::in_memory(),
        scope(),
        Arc::clone(&provider),
        &[
            ("first rule probe", "remembered answer 1"),
            ("second rule probe", "remembered answer 2"),
        ],
        false,
        Some(files),
    )
    .await?;
    let requests = provider.requests.lock().expect("requests");
    assert_eq!(requests.len(), 2);
    let rules = |request: &ProviderRequest| {
        request
            .messages
            .iter()
            .filter(|message| message.role() == Role::System)
            .filter_map(Message::content)
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        rules(&requests[0]).contains("RULE_BEFORE_EDIT"),
        "the initial project instructions must reach the provider"
    );
    assert!(
        rules(&requests[1]).contains("RULE_AFTER_EDIT"),
        "later provider instructions must observe changed workspace rules"
    );
    assert!(
        !rules(&requests[1]).contains("RULE_BEFORE_EDIT"),
        "stale rules must not remain in the instruction prefix"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn a_terminal_provider_failure_preserves_partial_history_for_the_next_turn() -> anyhow::Result<()> {
    let provider = Arc::new(Answering {
        fail_first: true,
        ..Answering::default()
    });
    dialogue(
        HostStores::in_memory(),
        scope(),
        Arc::clone(&provider),
        &[
            ("interrupted question", "request failed:"),
            ("continue after interruption", "remembered answer 2"),
        ],
        false,
        None,
    )
    .await?;
    let requests = provider.requests.lock().expect("requests");
    assert_eq!(requests.len(), 2);
    let resumed = conversation(&requests[1]);
    assert_eq!(resumed.first(), Some(&Message::user("interrupted question")));
    assert!(
        resumed.iter().any(|message| message.role() == Role::Assistant
            && message
                .content()
                .is_some_and(|text| text.contains("preserved partial response"))),
        "the next turn must retain the interrupted response"
    );
    assert_eq!(resumed.last(), Some(&Message::user("continue after interruption")));
    Ok(())
}

fn split_image_request() -> trogonai_harness_contracts::provider::RequestData {
    let bytes = b"\x89PNG\r\n\x1a\nbody".to_vec();
    let image = ImageAttachment {
        id: 1,
        path: "captured.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("captured-image".to_owned()),
        snapshot_sha256: Some(ContentHash::of(&bytes).to_string()),
    };
    let verified = trogonai_harness_images::VerifiedSnapshot::verify(&image, bytes).expect("verified image");
    RequestData {
        model: ModelId::new("rust/test1").expect("model"),
        instructions: vec![Message::system("current project instructions")],
        messages: vec![Message::User {
            content: "inspect the captured image".to_owned(),
            images: vec![image],
        }],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::attached_to(0, vec![verified]),
    }
}

#[tokio::test]
async fn host_provider_rejoins_instruction_and_image_message_indexes() -> anyhow::Result<()> {
    let provider = Arc::new(Answering::default());
    let service = support::host_provider_service(provider.clone());
    let request = trogonai_harness_wasmtime_host::provider_conversion::request_to_wit(&split_image_request())?;
    let _stream = service.stream_component(request).await?;
    let requests = provider.requests.lock().expect("requests");
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].images.for_message(0).is_empty(),
        "system instructions cannot own the user's image"
    );
    assert_eq!(
        requests[0].images.for_message(1).len(),
        1,
        "the image must stay bound to its user message when instructions are prepended"
    );
    Ok(())
}

#[test]
fn component_images_cannot_be_bound_to_an_assistant_message() -> anyhow::Result<()> {
    let mut request = split_image_request();
    request.messages[0] = Message::assistant(Some("not an image owner".to_owned()), Vec::new());
    let wire = trogonai_harness_wasmtime_host::provider_conversion::request_to_wit(&request)?;
    assert!(
        trogonai_harness_wasmtime_host::provider_conversion::request_from_wit(wire).is_err(),
        "untrusted image groups require a user message"
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum CommitRefusal {
    Any,
    History,
}

struct RefusingSessions {
    refusal: CommitRefusal,
    checkpoints: AtomicUsize,
    rejected: AtomicUsize,
    inner: trogonai_harness_wasmtime_host::InMemorySessionBackend,
    attempts: AtomicUsize,
}

impl trogonai_harness_wasmtime_host::SessionBackend for RefusingSessions {
    fn session_load(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> trogonai_harness_wasmtime_host::StorageFuture<
        '_,
        Result<
            Option<trogonai_harness_wasmtime_host::core::trogonstack::trogonai::types::VersionedBytes>,
            trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError,
        >,
    > {
        self.inner.session_load(scope, id)
    }
    fn session_commit(
        &self,
        scope: &StoreScope,
        id: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> trogonai_harness_wasmtime_host::StorageFuture<
        '_,
        Result<Vec<u8>, trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError>,
    > {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let text = match std::str::from_utf8(&value) {
            Ok(text) => text,
            Err(_) => return Box::pin(async { Err(SessionError::InvalidRecord) }),
        };
        let (state, _, _) = trogonai_harness_session::session_envelope::decode_session_envelope(text);
        let state = match decode_state(&state, DecodeLimits::default()) {
            Ok(state) => state,
            Err(_) => return Box::pin(async { Err(SessionError::InvalidRecord) }),
        };
        if matches!(self.refusal, CommitRefusal::Any) || !state.history.is_empty() {
            self.rejected.fetch_add(1, Ordering::SeqCst);
            return Box::pin(async { Err(SessionError::Failed) });
        }
        let checkpoint = self.inner.session_commit(scope, id, value, expected_revision);
        Box::pin(async move {
            let revision = checkpoint.await?;
            self.checkpoints.fetch_add(1, Ordering::SeqCst);
            Ok(revision)
        })
    }
    fn session_list(
        &self,
        scope: &StoreScope,
    ) -> trogonai_harness_wasmtime_host::StorageFuture<
        '_,
        Result<
            Vec<trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionMetadata>,
            trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError,
        >,
    > {
        self.inner.session_list(scope)
    }
    fn session_remove(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> trogonai_harness_wasmtime_host::StorageFuture<
        '_,
        Result<(), trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError>,
    > {
        self.inner.session_remove(scope, id)
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn a_refused_quit_commit_never_repaints_after_terminal_release() -> anyhow::Result<()> {
    let component = support::required_component("trogonai-term.wasm");
    let sessions = Arc::new(RefusingSessions {
        refusal: CommitRefusal::History,
        checkpoints: AtomicUsize::new(0),
        rejected: AtomicUsize::new(0),
        inner: trogonai_harness_wasmtime_host::InMemorySessionBackend::new(),
        attempts: AtomicUsize::new(0),
    });
    let (send, receive) = tokio::sync::mpsc::unbounded_channel();
    let provider = Arc::new(Answering {
        events: Mutex::new(Some(receive)),
        ..Default::default()
    });
    let keys = Keys::default();
    let screen = Screen::default();
    let host = state(
        HostStores::in_memory().with_sessions(sessions.clone()),
        scope(),
        Arc::clone(&provider),
        &keys,
        &screen,
        None,
    );
    let run = run_terminal_with_state(component, host, Some(br#"{"model":"rust/test1"}"#.to_vec()));
    let person = async {
        screen.wait_visible(|text| text.contains('┃')).await?;
        keys.press(b"quit before this provider finishes\r");
        send.send(Ok(StreamEvent::Content("partial answer before quit".to_owned())))?;
        screen
            .wait_visible(|text| text.contains("partial answer before quit"))
            .await?;
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };
    let (ran, ()) = tokio::time::timeout(support::HANG_GUARD, async {
        tokio::try_join!(async { Ok::<_, anyhow::Error>(run.await) }, person)
    })
    .await
    .map_err(|_| anyhow::anyhow!("quit probe stalled: {}", screen.visible()))??;
    assert!(ran.is_err(), "a refused interrupted-turn commit must report failure");
    assert!(sessions.attempts.load(Ordering::SeqCst) > 0);
    assert!(sessions.checkpoints.load(Ordering::SeqCst) > 0);
    assert_eq!(sessions.rejected.load(Ordering::SeqCst), 1);
    assert_eq!(provider.requests.lock().expect("requests").len(), 1);
    tokio::time::timeout(support::HANG_GUARD, send.closed()).await?;
    assert_eq!(
        *keys.state.raw_mode_changes.lock().expect("raw mode changes"),
        vec![true, false]
    );
    let release = keys.state.release_offset.load(Ordering::SeqCst);
    assert!(release > 0);
    let output = screen.bytes.lock().expect("screen");
    let after = String::from_utf8_lossy(&output[release..]);
    assert!(
        after.contains("trogonai-agent terminal failed:"),
        "stderr must report the refused quit commit: {after:?}"
    );
    assert!(
        !after.contains('\x1b'),
        "no retained frame may paint after raw terminal ownership is released: {after:?}"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn a_terminal_session_commit_failure_is_reported_instead_of_claiming_success() -> anyhow::Result<()> {
    let sessions = Arc::new(RefusingSessions {
        refusal: CommitRefusal::History,
        checkpoints: AtomicUsize::new(0),
        rejected: AtomicUsize::new(0),
        inner: trogonai_harness_wasmtime_host::InMemorySessionBackend::new(),
        attempts: AtomicUsize::new(0),
    });
    let provider = Arc::new(Answering::default());
    let keys = Keys::default();
    let screen = Screen::default();
    let host = state(
        HostStores::in_memory().with_sessions(sessions.clone()),
        scope(),
        Arc::clone(&provider),
        &keys,
        &screen,
        None,
    );
    let component = support::required_component("trogonai-term.wasm");
    let run = run_terminal_with_state(component, host, Some(br#"{"model":"rust/test1"}"#.to_vec()));
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"a question that cannot be saved\r");
        screen
            .wait_for(|text| text.contains("session could not be saved"))
            .await
    };
    let (ran, person) = tokio::time::timeout(support::HANG_GUARD, async { tokio::join!(run, person) })
        .await
        .map_err(|_| anyhow::anyhow!("terminal persistence failure stalled: {}", screen.text()))?;
    person?;
    assert!(
        sessions.attempts.load(Ordering::SeqCst) > 0,
        "the completed conversation must reach the host session commit seam"
    );
    assert!(sessions.checkpoints.load(Ordering::SeqCst) > 0);
    assert_eq!(sessions.rejected.load(Ordering::SeqCst), 1);
    assert_eq!(provider.requests.lock().expect("requests").len(), 1);
    let error = ran.expect_err("a refused session commit cannot be reported as a successful run");
    assert!(
        format!("{error:#}").contains("terminal run failed"),
        "the host must receive the guest's terminal run failure: {error:#}"
    );
    assert!(screen.text().contains("trogonai-agent terminal failed:"));
    assert_eq!(
        *keys.state.raw_mode_changes.lock().expect("raw mode changes"),
        vec![true, false],
        "the terminal must enter raw mode and restore it before returning the error"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn a_refused_initial_checkpoint_stops_before_provider_work() -> anyhow::Result<()> {
    let component = support::required_component("trogonai-term.wasm");
    let sessions = Arc::new(RefusingSessions {
        refusal: CommitRefusal::Any,
        checkpoints: AtomicUsize::new(0),
        rejected: AtomicUsize::new(0),
        inner: trogonai_harness_wasmtime_host::InMemorySessionBackend::new(),
        attempts: AtomicUsize::new(0),
    });
    let provider = Arc::new(Answering::default());
    let keys = Keys::default();
    let screen = Screen::default();
    let host = state(
        HostStores::in_memory().with_sessions(sessions.clone()),
        scope(),
        Arc::clone(&provider),
        &keys,
        &screen,
        None,
    );
    let run = run_terminal_with_state(component, host, Some(br#"{"model":"rust/test1"}"#.to_vec()));
    let person = async {
        screen.wait_visible(|text| text.contains('┃')).await?;
        keys.press(b"question with a refused initial checkpoint\r");
        screen
            .wait_for(|text| text.contains("trogonai-agent terminal failed:"))
            .await
    };
    let (ran, person) = tokio::time::timeout(support::HANG_GUARD, async { tokio::join!(run, person) }).await?;
    person?;
    assert!(ran.is_err(), "an unacknowledged root cannot start a provider turn");
    assert_eq!(sessions.checkpoints.load(Ordering::SeqCst), 0);
    assert_eq!(sessions.rejected.load(Ordering::SeqCst), 1);
    assert!(provider.requests.lock().expect("requests").is_empty());
    assert_eq!(
        *keys.state.raw_mode_changes.lock().expect("raw mode changes"),
        vec![true, false]
    );
    let release = keys.state.release_offset.load(Ordering::SeqCst);
    assert!(release > 0);
    let output = screen.bytes.lock().expect("screen");
    assert!(!String::from_utf8_lossy(&output[release..]).contains('\x1b'));
    Ok(())
}

/// What a person types, delivered to the guest as its terminal stdin.
#[derive(Clone, Default)]
struct Keys {
    state: Arc<KeysState>,
}

#[derive(Default)]
struct KeysState {
    bytes: Mutex<VecDeque<u8>>,
    closed: AtomicBool,
    waker: AtomicWaker,
    raw_mode_changes: Mutex<Vec<bool>>,
    size: Mutex<Option<(u16, u16)>>,
    size_error: AtomicBool,
    invalid_size_reads: AtomicUsize,
    release_offset: AtomicUsize,
}

impl Keys {
    fn press(&self, bytes: &[u8]) {
        self.state
            .bytes
            .lock()
            .expect("key queue")
            .extend(bytes.iter().copied());
        self.state.waker.wake();
    }

    fn pending(&self) -> bool {
        !self.state.bytes.lock().expect("key queue").is_empty()
    }
}

impl IsTerminal for Keys {
    fn is_terminal(&self) -> bool {
        true
    }
}

impl StdinStream for Keys {
    fn async_stream(&self) -> Box<dyn AsyncRead + Send + Sync> {
        Box::new(KeysReader {
            state: Arc::clone(&self.state),
        })
    }
}

struct KeysReader {
    state: Arc<KeysState>,
}

impl AsyncRead for KeysReader {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let read = |buffer: &mut ReadBuf<'_>| {
            let mut bytes = self.state.bytes.lock().expect("key queue");
            let count = bytes.len().min(buffer.remaining());
            if count > 0 {
                let chunk = bytes.drain(..count).collect::<Vec<_>>();
                buffer.put_slice(&chunk);
            }
            count
        };
        if read(buffer) > 0 || self.state.closed.load(Ordering::SeqCst) {
            return Poll::Ready(Ok(()));
        }
        self.state.waker.register(context.waker());
        if read(buffer) > 0 || self.state.closed.load(Ordering::SeqCst) {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }
}

/// Everything the guest painted, as its terminal stdout and stderr.
#[derive(Clone)]
struct Screen {
    bytes: Arc<Mutex<Vec<u8>>>,
    grid: Arc<Mutex<trogonai_harness_terminal::engine::Grid>>,
}

impl Default for Screen {
    fn default() -> Self {
        Self {
            bytes: Arc::default(),
            grid: Arc::new(Mutex::new(
                trogonai_harness_terminal::engine::Grid::new(80, 24).expect("terminal grid"),
            )),
        }
    }
}

impl Screen {
    fn visible(&self) -> String {
        grid_text(&self.grid.lock().expect("screen grid"))
    }

    async fn wait_visible(&self, ready: impl Fn(&str) -> bool) -> anyhow::Result<()> {
        tokio::time::timeout(support::HANG_GUARD, async {
            while !ready(&self.visible()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("terminal screen did not settle: {}", self.visible()))
    }

    fn resize(&self, keys: &Keys, rows: u16, cols: u16) {
        self.grid
            .lock()
            .expect("screen grid")
            .resize(cols, rows)
            .expect("terminal resize");
        *keys.state.size.lock().expect("terminal size") = Some((rows, cols));
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes.lock().expect("screen")).into_owned()
    }

    async fn wait_for(&self, ready: impl Fn(&str) -> bool) -> anyhow::Result<()> {
        tokio::time::timeout(support::HANG_GUARD, async {
            while !ready(&self.text()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("the terminal never painted what was waited for"))
    }
}

impl IsTerminal for Screen {
    fn is_terminal(&self) -> bool {
        true
    }
}

impl StdoutStream for Screen {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(ScreenWriter {
            bytes: Arc::clone(&self.bytes),
            grid: Arc::clone(&self.grid),
        })
    }
}

struct ScreenWriter {
    bytes: Arc<Mutex<Vec<u8>>>,
    grid: Arc<Mutex<trogonai_harness_terminal::engine::Grid>>,
}

impl AsyncWrite for ScreenWriter {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, data: &[u8]) -> Poll<std::io::Result<usize>> {
        self.bytes.lock().expect("screen").extend_from_slice(data);
        self.grid
            .lock()
            .expect("screen grid")
            .feed(data)
            .expect("valid terminal output");
        Poll::Ready(Ok(data.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// A terminal that is always 24x80, dark, and readable exactly when a key
/// is waiting.
struct ScriptedTerminal {
    keys: Keys,
    screen: Screen,
}

impl NativeTerminalCapability for ScriptedTerminal {
    fn size(&self) -> Result<TerminalSize, TerminalError> {
        if self.keys.state.size_error.load(Ordering::SeqCst) {
            self.keys.state.invalid_size_reads.fetch_add(1, Ordering::SeqCst);
            return Err(TerminalError::TimedOut);
        }
        let (rows, columns) = self.keys.state.size.lock().expect("terminal size").unwrap_or((24, 80));
        if rows < 3 || columns == 0 {
            self.keys.state.invalid_size_reads.fetch_add(1, Ordering::SeqCst);
        }
        Ok(TerminalSize { columns, rows })
    }

    fn poll_input(&self, timeout_ms: Option<u32>) -> Result<InputReadiness, TerminalError> {
        if self.keys.pending() {
            return Ok(InputReadiness::Readable);
        }
        // The native poll blocks on the descriptor; this one rests briefly so
        // an idle guest does not spin, but never for long, since the executor
        // that feeds the keys and answers the broker shares this thread.
        let rest = timeout_ms.map_or(5, |millis| millis.min(5));
        if rest > 0 {
            std::thread::sleep(Duration::from_millis(u64::from(rest)));
        }
        Ok(if self.keys.pending() {
            InputReadiness::Readable
        } else {
            InputReadiness::TimedOut
        })
    }

    fn set_title(&self, _: String) -> Result<(), TerminalError> {
        Ok(())
    }

    fn set_raw_mode(&self, enabled: bool) -> Result<(), TerminalError> {
        if !enabled {
            self.keys
                .state
                .release_offset
                .store(self.screen.bytes.lock().expect("screen").len(), Ordering::SeqCst);
        }
        self.keys
            .state
            .raw_mode_changes
            .lock()
            .expect("raw mode changes")
            .push(enabled);
        Ok(())
    }

    fn cursor_position(&self) -> Result<Cursor, TerminalError> {
        Ok(Cursor { row: 1, column: 1 })
    }

    fn query_background(&self) -> Result<Background, TerminalError> {
        Ok(Background {
            light: false,
            color: Rgb {
                red: 0,
                green: 0,
                blue: 0,
            },
        })
    }
}

fn grid_text(grid: &trogonai_harness_terminal::engine::Grid) -> String {
    (1..=grid.rows())
        .map(|row| {
            (1..=grid.cols())
                .filter_map(|col| grid.cell_at(row, col))
                .filter(|cell| cell.width > 0)
                .map(|cell| cell.codepoint)
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn wait_invalid_size_read(keys: &Keys, previous: usize) -> anyhow::Result<()> {
    tokio::time::timeout(support::HANG_GUARD, async {
        while keys.state.invalid_size_reads.load(Ordering::SeqCst) <= previous {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("guest did not observe transient terminal geometry"))
}
