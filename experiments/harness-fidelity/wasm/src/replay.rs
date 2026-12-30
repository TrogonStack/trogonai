//! Run an archived scenario. Only the fixture, reply script and paired launch
//! facts cross the boundary. The expected requests stay with the observer.
mod commands;
mod opening;
mod wire;

use crate::{
    Admission, Checkpoint,
    compose::{Command, Opening},
    plan::Registration,
    runtime::GuestSession,
    store::Store,
};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE},
};
use commands::Commands;
use flate2::read::ZlibDecoder;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Read, path::PathBuf, rc::Rc, sync::Arc};
use trogonai_harness_acp::{
    prompt::handle_prompt::AcpPromptHandler,
    prompt_seam::{PromptError, PromptHandler, PromptHandles, PromptRequest, TerminalOutcome},
};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::{
    FileSystem,
    memory::{FixedEntropy, MemoryFileSystem, OfflineTransport},
    private_state::{LeafName, memory::MemoryPrivateDir},
};
use trogonai_harness_style::{BashTool, TranscriptFile};
use trogonai_harness_tools::SessionToolResults;
use trogonai_harness_types::SessionId;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    fixture: Fixture,
    registration: Registration,
    plan: String,
    artifact: String,
    checkpoint: Option<String>,
    receipt: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    case: String,
    cwd: PathBuf,
    home: PathBuf,
    project: PathBuf,
    private: PathBuf,
    session_id: String,
    recovery_name: String,
    #[serde(default)]
    controlled_shell: bool,
    date: String,
    os: String,
    arch: String,
    trust: String,
    files: BTreeMap<PathBuf, String>,
    dirs: Vec<PathBuf>,
    prompts: Vec<String>,
    scripts: Vec<Vec<Value>>,
    repeat: usize,
    model: Model,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Model {
    id: String,
    context_window: u32,
    max_output_tokens: u32,
    supports_images: bool,
    supports_reasoning: bool,
}

use std::cell::RefCell;
use trogonai_harness_output::session_event::{SessionEvent, SessionObserver};
use trogonai_harness_types::TurnId;

#[derive(Default)]
struct Observation {
    events: RefCell<Vec<Value>>,
    error: RefCell<Option<String>>,
}

impl SessionObserver for Observation {
    fn observe(&self, _: &SessionId, turn: TurnId, event: SessionEvent) {
        let summary = match event {
            SessionEvent::ToolStarted {
                call_id, tool_name, ..
            } => json!({"start":call_id,"tool":tool_name}),
            SessionEvent::ToolFinished {
                call_id, outcome, ..
            } => json!({"finish":call_id,"outcome":outcome}),
            SessionEvent::Compaction { .. } | SessionEvent::TurnFinished { .. } => json!(event),
            _ => return,
        };
        self.events
            .borrow_mut()
            .push(json!({"turn":turn,"event":summary}));
    }
}
struct Handler(trogonai_harness_config::Registry, Rc<Observation>);

#[async_trait(?Send)]
impl PromptHandler<OfflineTransport> for Handler {
    async fn handle_prompt(
        &self,
        handles: PromptHandles<OfflineTransport>,
        request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        wire::bind(&handles, &self.0)?;
        let outcome = AcpPromptHandler.handle_prompt(handles, request).await?;
        if let TerminalOutcome::RpcError(error) = &outcome {
            self.1.error.replace(Some(error.message.clone()));
        }
        Ok(outcome)
    }
}

pub fn run(data: &str, live: bool) -> Result<Value> {
    ensure!(data.len() <= 1_000_000, "compressed fixture too large");
    let compressed = hex::decode(data)?;
    let mut decoder = ZlibDecoder::new(compressed.as_slice());
    let mut raw = Vec::new();
    decoder.by_ref().take(8_000_001).read_to_end(&mut raw)?;
    ensure!(
        raw.len() <= 8_000_000 && decoder.total_in() == compressed.len() as u64,
        "invalid fixture size"
    );
    let input: Input = serde_json::from_slice(&raw)?;
    futures_executor::block_on(input.execute(live))
}

impl Fixture {
    async fn workspace(&self, files: &MemoryFileSystem) -> Result<BTreeMap<PathBuf, String>> {
        let mut hashes = BTreeMap::new();
        for path in files.paths() {
            if let Ok(rel) = path.strip_prefix(&self.project)
                && !rel.starts_with(".git")
            {
                hashes.insert(
                    rel.to_owned(),
                    hex::encode(Sha256::digest(files.read(&path).await?)),
                );
            }
        }
        Ok(hashes)
    }
}

impl Input {
    async fn execute(self, live: bool) -> Result<Value> {
        let f = self.fixture;
        let cwd = f.cwd.to_str().context("invalid cwd")?;
        let reg = &self.registration;
        let admitted = Admission::open(
            reg,
            &f.session_id,
            cwd,
            &self.artifact,
            &self.plan,
            self.checkpoint,
            self.receipt,
        )?;
        let settings = admitted.settings;
        ensure!(
            !settings.completion,
            "replay has no workspace completion contract"
        );
        ensure!(
            matches!(
                (settings.opening, settings.system_guidance),
                (Opening::Pi, true) | (Opening::FreeHand, false)
            ),
            "unsupported replay guidance placement"
        );
        ensure!(
            f.scripts.len() == f.prompts.len()
                && (1..=2).contains(&f.prompts.len())
                && f.scripts.iter().all(|s| !s.is_empty()),
            "invalid prompt sequence"
        );
        if live {
            ensure!(
                cfg!(feature = "hosted")
                    && f.prompts.len() == 1
                    && f.repeat == 1
                    && f.scripts == [vec![Value::Null]]
                    && f.files.is_empty()
                    && admitted.checkpoint.is_none(),
                "live probe requires an empty workspace"
            );
        }
        let budget = f.repeat > 1;
        ensure!(
            if budget {
                f.repeat == 1000 && f.scripts.len() == 1 && f.scripts[0].len() == 1
            } else {
                f.repeat == 1
            },
            "invalid repeat"
        );
        let key = hex::encode(Sha256::digest(serde_json::to_vec(&f)?));
        let id = SessionId::new(f.session_id.clone())?;
        let (store, initial, index, offset) = match admitted.checkpoint {
            Some(saved) => {
                ensure!(
                    saved.change == key && f.prompts.len() == 2,
                    "wrong checkpoint inputs"
                );
                let (files, offset): (BTreeMap<PathBuf, String>, usize) =
                    serde_json::from_str(&saved.app)?;
                ensure!(offset == f.scripts[0].len(), "incomplete first prompt");
                (
                    Store::restore(&id, saved.state.as_bytes()).await?,
                    files,
                    1,
                    offset,
                )
            }
            None => (Store::default(), f.files.clone(), 0, 0),
        };
        let mut files = MemoryFileSystem::new()
            .with_directory("/")
            .with_directory("/private")
            .with_directory("/private/tmp")
            .with_directory(f.project.join(".git"));
        for path in &f.dirs {
            files = files.with_directory(path);
        }
        for (path, data) in initial {
            files = files.with_bytes(path, STANDARD.decode(data)?);
        }
        let before = f.workspace(&files).await?;
        let commands = Arc::new(Commands::new(
            files.clone(),
            f.cwd.clone(),
            f.private.clone(),
            settings.command == Command::FreeHand,
            f.controlled_shell,
        ));
        let directory = MemoryPrivateDir::new();
        let results = Arc::new(
            SessionToolResults::new(directory.clone(), f.private.display().to_string())
                .with_shell_session("loopback", &f.model.id, Some("medium")),
        );
        let leaf = LeafName::new(f.recovery_name.clone())?;
        let configure = |tool: BashTool| {
            tool.with_workspace_session(commands.clone(), results.clone())
                .with_command_timer(Commands::stopwatch)
                .with_preferred_recovery_name(leaf.clone())
        };
        // Only the closed fixture workspace has this preauthorized grant.
        let mut style = settings.style(PermissionMode::Yolo);
        if settings.transcript {
            style.call_hook = Some(|files, paths| {
                Arc::new(
                    TranscriptFile::new(files, paths)
                        .with_response_notes()
                        .with_status_elapsed(|_| std::time::Duration::ZERO),
                )
            });
        }
        let tools = settings.bash_tools("node", configure)?;
        let cfg = settings.bind(&style, &f.model.id, &f.cwd, &f.home, tools)?;
        let script = (0..f.repeat)
            .flat_map(|_| f.scripts.iter().flatten().cloned())
            .collect();
        let replay = wire::Replay::new(script, offset, budget, live);
        let m = &f.model;
        ensure!(m.supports_reasoning, "expected reasoning model");
        let registry = wire::registry(
            &m.id,
            m.context_window,
            m.max_output_tokens,
            m.supports_images,
        )?;
        let provider = replay.provider(
            &m.id,
            m.context_window,
            m.max_output_tokens,
            m.supports_images,
        )?;
        let guest = GuestSession {
            files: files.clone(),
            store,
            checks: Default::default(),
        };
        let observed = Rc::new(Observation::default());
        let runtime = guest
            .open_with(
                cfg.with_stream_provider(provider),
                index > 0,
                cwd,
                FixedEntropy::repeating(URL_SAFE.decode(&f.session_id)?),
                Rc::new(Handler(registry, observed.clone())),
            )
            .await?;
        ensure!(runtime.id() == &id, "wrong session");
        guest.store.bind(&runtime).await?;
        let active = f
            .open_style(
                settings.opening,
                &style,
                runtime,
                Arc::new(files.clone()),
                index > 0,
            )
            .await?;
        active.observe(observed.clone());
        let reply = active.prompt(&f.prompts[index]).await;
        active.close();
        let after = f.workspace(&files).await?;
        let mut recovery = BTreeMap::new();
        if let Some(dir) = directory.dir(".bash-output") {
            for name in dir.names() {
                let data = dir.read(&name).context("missing recovery file")?;
                recovery.insert(
                    f.private.join(".bash-output").join(name),
                    hex::encode(Sha256::digest(data)),
                );
            }
        }
        let consumed = replay.consumed();
        let checkpoint = if reply.is_ok()
            && index == 0
            && f.prompts.len() == 2
            && consumed == f.scripts[0].len()
        {
            ensure!(
                recovery.is_empty(),
                "recovery directory cannot be checkpointed"
            );
            let mut snapshot = BTreeMap::new();
            for path in files.paths() {
                snapshot.insert(path.clone(), STANDARD.encode(files.read(&path).await?));
            }
            Some(
                Checkpoint {
                    plan: self.plan.clone(),
                    change: key,
                    app: serde_json::to_string(&(snapshot, consumed))?,
                    state: String::from_utf8(guest.store.snapshot().await?)?,
                }
                .pack()?,
            )
        } else {
            None
        };
        let receipt = checkpoint.as_deref().map(Checkpoint::digest);
        Ok(
            json!({"case":f.case,"agent":reg.agent,"revision":reg.revision,"settings":settings,"plan":self.plan,"requests":replay.requests(),"consumed":consumed,
        "before":before,"after":after,"session_recovery":recovery,"captures":commands.captures(),
        "events":observed.events.take(),"rpc_error":observed.error.take(),
        "answer":reply.as_ref().ok().map(|r|r.answer.trim()),"notices":reply.as_ref().ok().map(|r|&r.notices),
        "failure":reply.err().map(|e|e.to_string()),"checkpoint":checkpoint,"receipt":receipt}),
        )
    }
}
