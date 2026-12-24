//! Children that asked for a git worktree of their own, driven through the
//! real runtime over a real repository.
//!
//! The process seam is a plain `std::process` runner, as in the workspace
//! crate's worktree tests: what is pinned here is what the runtime does with
//! the worktree git makes, not how a host spawns git. The session store stays
//! in memory; only the repository and the worktrees are on disk.

#![allow(clippy::expect_used, clippy::panic)]
#![cfg(all(unix, not(target_arch = "wasm32")))]

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::{Value, json};

use trogonai_harness_agent::subagent_execution::owner::ResumeAccess;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::ChildRunner;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::{ChildSessionStart, Runtime};
use trogonai_harness_agent::subagent_execution::turn_context::{TurnContext, TurnUsage};
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{
    CancelToken, Clock, Command, Entropy, ExitStatus, Mode as FileMode, OutputCompleteness, ParentEnvironment,
    ProcessError, ProcessOutput, ProcessSpawn, Timer,
};
use trogonai_harness_images::SnapshotUnavailableError;
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::log::Options as SessionLogOptions;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::resume::LegacyImageRepair;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::start_writable_session;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::ResumeOptions;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot};
use trogonai_harness_subagent::authority::{HostAuthority, HostAuthorityInput, HostResolveError, HostResolver};
use trogonai_harness_subagent::command::Command as SubagentCommand;
use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_subagent::model_contract::ModelRequest;
use trogonai_harness_subagent::scheduler_persistence::{LedgerScope, SchedulerPersistence};
use trogonai_harness_subagent::tool_host::options::{CatalogSnapshotResolver, Defaults, ExecuteOptions};
use trogonai_harness_subagent::{AdmissionSnapshot, QueuedMessage};
use trogonai_harness_tools::subagent::{Call, decode_call};
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::config::{ConversationLanguage, ReasoningEffort};
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, Profile, SessionId, ToolCallId, UserTurn};
use trogonai_harness_workspace::TRUSTED_GIT_PROGRAMS;
use trogonai_harness_workspace::worktree::AgentHome;

const HOME: &str = "/home/ada";
const ROOT: &str = "root-session";

/// A repository with one commit, an agent home beside it, and a home for
/// git that holds no configuration.
struct Fixture {
    root: PathBuf,
    work: PathBuf,
    home: PathBuf,
    agent_home: PathBuf,
    git: PathBuf,
}

impl Fixture {
    /// `None` on a machine with no trusted git, where there is nothing to pin.
    fn committed() -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let git = TRUSTED_GIT_PROGRAMS
            .iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())?;
        let root = std::env::temp_dir().join(format!(
            "trogonai-agent-worktree-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for dir in ["work", "home", "agent"] {
            fs::create_dir_all(root.join(dir)).expect("fixture directory");
        }
        let root = fs::canonicalize(root).expect("fixture root resolves");
        let fixture = Self {
            work: root.join("work"),
            home: root.join("home"),
            agent_home: root.join("agent"),
            root,
            git,
        };
        fixture.git(&fixture.work, &["init", "-q", "-b", "main"]);
        fs::write(fixture.work.join("tracked.txt"), "committed\n").expect("tracked file");
        fixture.git(&fixture.work, &["add", "."]);
        fixture.git(&fixture.work, &["commit", "-q", "-m", "initial"]);
        Some(fixture)
    }

    fn git(&self, dir: &Path, arguments: &[&str]) -> String {
        let output = std::process::Command::new(&self.git)
            .args([
                "-c",
                "user.name=trogonai",
                "-c",
                "user.email=trogonai@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(arguments)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", &self.home)
            .stdin(Stdio::null())
            .output()
            .expect("fixture git runs");
        assert!(
            output.status.success(),
            "fixture git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("utf-8 git output")
    }

    fn branches(&self) -> String {
        self.git(&self.work, &["branch", "--format=%(refname:short)"])
    }

    fn process(&self) -> Git {
        Git {
            home: self.home.clone(),
        }
    }

    fn agent_home(&self) -> AgentHome {
        AgentHome::new(&self.agent_home).expect("an absolute agent home")
    }

    fn work_root(&self) -> WorkspaceRoot {
        WorkspaceRoot::new(self.work.to_str().expect("a utf-8 fixture")).expect("absolute")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Runs a command as written, with git kept off the machine's own config.
struct Git {
    home: PathBuf,
}

#[async_trait]
impl ProcessSpawn for Git {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        let mut child = std::process::Command::new(&command.program);
        child.args(&command.args);
        if let Some(cwd) = &command.cwd {
            child.current_dir(cwd);
        }
        if command.parent_environment == ParentEnvironment::Cleared {
            child.env_clear();
        }
        child
            .envs(&command.env)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", &self.home)
            .stdin(Stdio::null());
        let output = child
            .output()
            .map_err(|error| ProcessError::SpawnFailed(error.to_string()))?;
        Ok(ProcessOutput {
            status: output.status.code().map_or(ExitStatus::Signal(9), ExitStatus::Code),
            stdout: output.stdout,
            stderr: output.stderr,
            completeness: OutputCompleteness::Complete,
        })
    }
}

/// [`Git`], except that every `worktree list` exits as a git that cannot
/// list worktrees would, with `stderr`.
struct ListingRefused {
    git: Git,
    stderr: &'static str,
}

#[async_trait]
impl ProcessSpawn for ListingRefused {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        if command.args.windows(2).any(|pair| pair == ["worktree", "list"]) {
            return Ok(ProcessOutput {
                status: ExitStatus::Code(128),
                stdout: Vec::new(),
                stderr: self.stderr.as_bytes().to_vec(),
                completeness: OutputCompleteness::Complete,
            });
        }
        self.git.run(command).await
    }
}

/// Mints a different id every time, so every child gets its own worktree.
#[derive(Default)]
struct Counting(AtomicUsize);

impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        let next = self.0.fetch_add(1, Ordering::Relaxed) as u8;
        bytes.fill(next.wrapping_add(1));
    }
}

#[derive(Debug)]
struct Settings;

#[async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences()
    }
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("rust/test1").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    }
}

struct Authority;

impl HostResolver for Authority {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Ok(HostAuthority::capture(HostAuthorityInput {
            tools: Vec::new(),
            integrations: Vec::new(),
            rules: trogonai_harness_permissions::PermissionRuleSet::new(Vec::new()),
            grants: trogonai_harness_permissions::SessionGrants::new(),
            permission_state: trogonai_harness_permissions::SessionPermissions::new(),
            mcp_view: None,
        }))
    }
}

struct NoImages;

#[async_trait(?Send)]
impl LegacyImageRepair for NoImages {
    async fn capture(
        &self,
        _images_dir: &Path,
        _attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Err(SnapshotUnavailableError)
    }

    async fn discard(&self, _path: &str) {}
}

/// The machine a runtime is built over, kept alive for its borrows.
struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: Counting,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
    store: SessionStore,
    resume: ResumeOptions,
}

impl Harness {
    fn rooted_at(root: WorkspaceRoot) -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
        home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
            .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
        let sessions = block_on(SessionsRoot::from_home(home.as_ref(), HOME, OpenMode::Writable))
            .expect("a root under a fresh home");
        let harness = Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: Counting::default(),
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
            store: SessionStore::new(sessions, root.clone(), Arc::new(Settings)),
            resume: ResumeOptions {
                allow_large_legacy: false,
                seed_preferences: None,
                log: SessionLogOptions::default(),
                keep_recorded_workspace: false,
            },
        };
        let started = block_on(start_writable_session(
            &harness.store,
            DurableSessionState::new(session(ROOT), root, UnixMillis::new(1), preferences()),
            &SessionLogOptions::default(),
            harness.child_session_start().wait,
            &harness.host(),
        ))
        .expect("the root session");
        drop(started);
        harness
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    fn child_session_start(&self) -> ChildSessionStart {
        ChildSessionStart {
            options: SessionLogOptions::default(),
            wait: HeldCommitWait {
                within: std::time::Duration::from_millis(2000),
                clock: Arc::clone(&self.clock),
                timer: Arc::clone(&self.timer),
                cancel: self.cancel.clone(),
            },
        }
    }

    fn access<'a>(&'a self, start: &'a ChildSessionStart) -> ResumeAccess<'a> {
        ResumeAccess {
            resume: &self.resume,
            images: &NoImages,
            wait: &start.wait,
        }
    }

    /// What `child`'s own session records as its workspace.
    fn child_root(&self, child: &SessionId) -> String {
        let state = block_on(self.store.load_read_only(
            child,
            &ResumeOptions {
                keep_recorded_workspace: true,
                ..self.resume.clone()
            },
            &self.host(),
        ))
        .expect("the child's session reads back");
        state.workspace_root.as_str().to_owned()
    }
}

fn session(name: &str) -> SessionId {
    SessionId::new(name).expect("a session id")
}

fn options(invocation: &str) -> ExecuteOptions<'static> {
    let preferences = preferences();
    ExecuteOptions {
        caller_id: session(ROOT),
        invocation_id: ToolCallId::new(invocation).expect("an invocation id"),
        parent_permission_mode: trogonai_harness_contracts::permission::PermissionMode::Ask,
        root_user_intent_context: None,
        root_user_evidence: None,
        defaults: Defaults {
            provider: trogonai_harness_types::ProviderId::Gateway,
            model: preferences.model,
            effort: preferences.effort,
            fast_mode: false,
            service_tier: preferences.service_tier,
            conversation_language: ConversationLanguage::default(),
        },
        max_result_bytes: 65_536,
        timestamp_ms: UnixMillis::new(100),
        relationship_approval_id: None,
        identity_epoch: None,
        progress: None,
        model_override_resolver: Box::new(CatalogSnapshotResolver::none()),
    }
}

fn command(value: Value) -> SubagentCommand {
    match decode_call(&json!({ "command": value })).expect("a command") {
        Call::Command(command) => command,
        Call::Request(_) => panic!("a command, not a request"),
    }
}

fn request(value: Value) -> ModelRequest {
    match decode_call(&json!({ "request": value })).expect("a request") {
        Call::Request(request) => request,
        Call::Command(_) => panic!("a request, not a command"),
    }
}

/// A child turn that does what a tool would, through the root the turn says
/// the child works in, and records what it was told and where it ran.
#[derive(Default)]
struct Working {
    /// A file the child writes, relative to its root, if any.
    writes: Option<&'static str>,
    seen: RefCell<Vec<(String, String)>>,
    turns: Cell<usize>,
}

impl Working {
    fn writing(path: &'static str) -> Self {
        Self {
            writes: Some(path),
            ..Self::default()
        }
    }
}

#[async_trait(?Send)]
impl ChildRunner for Working {
    async fn run(
        &self,
        turn: &mut TurnContext<'_>,
        message: QueuedMessage,
        _admission: AdmissionSnapshot,
        _cancel: &CancelToken,
        _communication: &mut Option<Box<dyn LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        self.turns.set(self.turns.get() + 1);
        let root = turn.workspace_root().as_str().to_owned();
        if let Some(path) = self.writes {
            fs::write(Path::new(&root).join(path), "written by the child\n")
                .map_err(|_| ServiceError::ProviderFailed)?;
        }
        self.seen.borrow_mut().push((message.content.clone(), root.clone()));
        let work = turn.active_work_id().expect("admitted work").clone();
        turn.commit(
            &work,
            AssistantHistoryTurn::new(UserTurn::new(message.content), "done").into(),
            TurnUsage {
                total_input_tokens: 1,
                total_output_tokens: 1,
            },
        )
        .await
        .map_err(|_| ServiceError::ProviderFailed)?;
        Ok(RunOutcome::Completed)
    }
}

fn parse(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| panic!("a JSON answer: {body}"))
}

#[test]
fn an_isolated_child_works_in_its_own_worktree_and_its_changes_stay_there() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    fs::write(fixture.work.join("draft.txt"), "the parent's own work\n").expect("parent edit");
    let harness = Harness::rooted_at(fixture.work_root());
    let host = harness.host();
    let start = harness.child_session_start();
    let process = fixture.process();
    let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start)
        .with_worktrees(Some(&process), Some(fixture.agent_home()));
    let runner = Working::writing("notes.txt");

    let answer = parse(&block_on(runtime.execute_owned(
        &runner,
        &harness.access(&start),
        &mut command(json!({"create": {
            "name": "scout", "mode": "one_off", "prompt": "take notes", "isolation": "worktree"
        }})),
        options("isolated-create"),
    )));

    assert_eq!(answer["ok"], true, "{answer}");
    let child = session(answer["child_id"].as_str().expect("the child"));
    let worktree = &answer["requested"]["worktree"];
    let path = PathBuf::from(worktree["path"].as_str().expect("a kept worktree"));
    assert!(path.starts_with(&fixture.agent_home), "{worktree}");
    assert_eq!(worktree["removed"], false);
    assert_eq!(worktree["changed_files"], json!(["notes.txt"]));
    assert_eq!(worktree["branch"], format!("trogonai/agent-{}", child.as_str()));
    assert_eq!(
        worktree["base_commit"].as_str(),
        Some(fixture.git(&fixture.work, &["rev-parse", "HEAD"]).trim())
    );
    // The child's session, and so every tool it runs, is rooted there.
    assert_eq!(harness.child_root(&child), path.to_str().expect("utf-8"));
    assert_eq!(runner.seen.borrow()[0].1, path.to_str().expect("utf-8"));
    assert!(path.join("notes.txt").is_file());
    assert!(!fixture.work.join("notes.txt").exists());
    assert!(
        fixture
            .branches()
            .contains(&format!("trogonai/agent-{}", child.as_str()))
    );
    // It was told where it works and what it does not have.
    let (told, _) = runner.seen.borrow()[0].clone();
    assert!(told.contains(path.to_str().expect("utf-8")), "{told}");
    assert!(told.contains("draft.txt"), "{told}");
    assert!(told.ends_with("take notes"), "{told}");
}

#[test]
fn an_unchanged_one_off_child_leaves_no_worktree_or_branch_behind() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let branches_before = fixture.branches();
    let harness = Harness::rooted_at(fixture.work_root());
    let host = harness.host();
    let start = harness.child_session_start();
    let process = fixture.process();
    let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start)
        .with_worktrees(Some(&process), Some(fixture.agent_home()));
    let runner = Working::default();

    let answer = parse(&block_on(runtime.execute_owned(
        &runner,
        &harness.access(&start),
        &mut command(json!({"create": {
            "name": "reader", "mode": "one_off", "prompt": "look around", "isolation": "worktree"
        }})),
        options("unchanged-create"),
    )));

    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(runner.turns.get(), 1);
    let worktree = &answer["requested"]["worktree"];
    assert_eq!(worktree["removed"], true, "{answer}");
    assert_eq!(worktree["path"], Value::Null);
    assert_eq!(worktree["changed_files"], json!([]));
    assert_eq!(fixture.branches(), branches_before);
    let worktrees = fixture.agent_home.join("worktrees");
    let left: Vec<_> = fs::read_dir(&worktrees)
        .map(|dirs| {
            dirs.flatten()
                .flat_map(|project| fs::read_dir(project.path()).into_iter().flatten().flatten())
                .collect()
        })
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");
    let child = session(answer["child_id"].as_str().expect("the child"));
    let record = block_on(harness.store.read_control(&child))
        .expect("the record reads")
        .expect("the child has one");
    assert!(record.worktree.expect("still recorded").removed);
}

#[test]
fn a_host_that_cannot_run_programs_refuses_isolation_before_any_child_is_saved() {
    let harness = Harness::rooted_at(WorkspaceRoot::new("/projects/trogonai").expect("absolute"));
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start);
    let runner = Working::default();
    let sessions_before = block_on(trogonai_harness_session::listing::list(&harness.store, &host)).len();

    let answer = parse(&block_on(runtime.execute_owned(
        &runner,
        &harness.access(&start),
        &mut command(json!({"create": {
            "name": "scout", "mode": "one_off", "prompt": "edit things", "isolation": "worktree"
        }})),
        options("no-process-create"),
    )));
    let managed = block_on(runtime.execute_managed(
        &runner,
        &request(json!({"action": "run", "task": "edit things", "isolation": "worktree"})),
        &options("no-process-run"),
        false,
        &harness.access(&start),
    ))
    .expect("a refusal is an answer, not an error");

    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error_code"], "isolation_unavailable");
    let reason = answer["requested"].as_str().expect("a reason");
    assert!(reason.contains("no_process"), "{reason}");
    let managed = parse(&managed.body);
    assert_eq!(managed["error_code"], "isolation_unavailable");
    assert!(
        managed["result"]
            .as_str()
            .is_some_and(|text| text.contains("no_process")),
        "{managed}"
    );
    assert_eq!(runner.turns.get(), 0);
    assert_eq!(
        block_on(trogonai_harness_session::listing::list(&harness.store, &host)).len(),
        sessions_before,
        "no child session was made"
    );
}

#[test]
fn a_worktree_git_would_not_make_is_refused_with_what_git_said() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let harness = Harness::rooted_at(fixture.work_root());
    let host = harness.host();
    let start = harness.child_session_start();
    let process = ListingRefused {
        git: fixture.process(),
        stderr: "fatal: simulated worktree listing failure",
    };
    let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start)
        .with_worktrees(Some(&process), Some(fixture.agent_home()));
    let runner = Working::default();

    let answer = parse(&block_on(runtime.execute_owned(
        &runner,
        &harness.access(&start),
        &mut command(json!({"create": {
            "name": "scout", "mode": "one_off", "prompt": "edit things", "isolation": "worktree"
        }})),
        options("refused-listing-create"),
    )));

    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error_code"], "isolation_unavailable", "{answer}");
    let reason = answer["requested"].as_str().expect("a reason");
    assert!(reason.contains("git_failed"), "{reason}");
    assert!(reason.contains("list worktrees"), "{reason}");
    assert!(reason.contains("simulated worktree listing failure"), "{reason}");
    assert_eq!(runner.turns.get(), 0);
}

#[test]
fn a_resumed_isolated_child_keeps_working_in_its_worktree() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let harness = Harness::rooted_at(fixture.work_root());
    let host = harness.host();
    let start = harness.child_session_start();
    let process = fixture.process();
    let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start)
        .with_worktrees(Some(&process), Some(fixture.agent_home()));
    let runner = Working::default();
    let access = harness.access(&start);

    let created = parse(&block_on(runtime.execute_owned(
        &runner,
        &access,
        &mut command(json!({"create": {
            "name": "keeper", "mode": "persistent", "isolation": "worktree"
        }})),
        options("persistent-create"),
    )));
    assert_eq!(created["ok"], true, "{created}");
    let child = created["child_id"].as_str().expect("the child").to_owned();
    let path = created["requested"]["worktree"]["path"]
        .as_str()
        .expect("a persistent child keeps its worktree")
        .to_owned();
    for (turn, content) in ["first", "second"].into_iter().enumerate() {
        let sent = parse(&block_on(runtime.execute_owned(
            &runner,
            &access,
            &mut command(json!({"message": {"send": {"id": child, "content": content}}})),
            options(&format!("send-{turn}")),
        )));
        assert_eq!(sent["ok"], true, "{sent}");
    }

    let seen = runner.seen.borrow();
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|(_, root)| root == &path), "{seen:?}");
    assert!(seen[0].0.contains("own git worktree"), "the first turn is briefed");
    assert_eq!(seen[1].0, "second", "only the first turn is briefed");
    assert_eq!(harness.child_root(&session(&child)), path);
}

#[test]
fn closing_an_unchanged_persistent_child_removes_its_worktree_and_reopening_restores_it() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let harness = Harness::rooted_at(fixture.work_root());
    let host = harness.host();
    let start = harness.child_session_start();
    let process = fixture.process();
    let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start)
        .with_worktrees(Some(&process), Some(fixture.agent_home()));
    let runner = Working::default();
    let access = harness.access(&start);
    let created = parse(&block_on(runtime.execute_owned(
        &runner,
        &access,
        &mut command(json!({"create": {
            "name": "idle", "mode": "persistent", "isolation": "worktree"
        }})),
        options("close-create"),
    )));
    let child = created["child_id"].as_str().expect("the child").to_owned();
    let path = PathBuf::from(
        created["requested"]["worktree"]["path"]
            .as_str()
            .expect("a kept worktree"),
    );

    let closed = parse(&block_on(runtime.execute_owned(
        &runner,
        &access,
        &mut command(json!({"lifecycle": {"action": "close", "id": child}})),
        options("close"),
    )));
    assert_eq!(closed["ok"], true, "{closed}");
    assert_eq!(closed["requested"]["worktree"]["removed"], true, "{closed}");
    assert!(!path.exists());

    let reopened = parse(&block_on(runtime.execute_owned(
        &runner,
        &access,
        &mut command(json!({"lifecycle": {"action": "reopen", "id": child}})),
        options("reopen"),
    )));
    assert_eq!(reopened["ok"], true, "{reopened}");
    assert!(path.join("tracked.txt").is_file(), "the worktree is back");
    assert_eq!(reopened["requested"]["worktree"]["removed"], false, "{reopened}");
}

#[test]
fn an_isolated_run_reports_its_worktree_in_the_terminal_result() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let harness = Harness::rooted_at(fixture.work_root());
    let host = harness.host();
    let start = harness.child_session_start();
    let process = fixture.process();
    let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start)
        .with_worktrees(Some(&process), Some(fixture.agent_home()));
    let runner = Working::writing("result.txt");

    let result = block_on(runtime.execute_managed(
        &runner,
        &request(json!({"action": "run", "task": "write it", "isolation": "worktree"})),
        &options("isolated-run"),
        false,
        &harness.access(&start),
    ))
    .expect("the run answers");

    let body = parse(&result.body);
    assert_eq!(body["ok"], true, "{body}");
    let worktree = &body["worktree"];
    assert_eq!(worktree["changed_files"], json!(["result.txt"]), "{body}");
    assert_eq!(worktree["removed"], false);
    let path = PathBuf::from(worktree["path"].as_str().expect("kept"));
    assert!(path.join("result.txt").is_file());
    assert!(!fixture.work.join("result.txt").exists());
    let (told, root) = runner.seen.borrow()[0].clone();
    assert_eq!(root, path.to_str().expect("utf-8"));
    assert!(told.ends_with("write it"), "{told}");
}

#[test]
fn a_shared_child_is_answered_and_recorded_exactly_as_before_isolation_existed() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let harness = Harness::rooted_at(fixture.work_root());
    let host = harness.host();
    let start = harness.child_session_start();
    let process = fixture.process();
    let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start)
        .with_worktrees(Some(&process), Some(fixture.agent_home()));
    let runner = Working::default();

    let body = block_on(runtime.execute_owned(
        &runner,
        &harness.access(&start),
        &mut command(json!({"create": {"name": "plain", "mode": "one_off", "prompt": "go"}})),
        options("shared-create"),
    ));
    let answer = parse(&body);
    let managed = block_on(runtime.execute_managed(
        &runner,
        &request(json!({"action": "run", "task": "go"})),
        &options("shared-run"),
        false,
        &harness.access(&start),
    ))
    .expect("the run answers");

    assert_eq!(answer["ok"], true, "{answer}");
    let requested = answer["requested"].as_object().expect("a receipt");
    let mut keys: Vec<_> = requested.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["event_sequence", "generation", "next", "outcome"]);
    assert!(!managed.body.contains("worktree"), "{}", managed.body);
    let child = session(answer["child_id"].as_str().expect("the child"));
    let record = block_on(harness.store.read_control(&child))
        .expect("the record reads")
        .expect("the child has one");
    assert_eq!(record.worktree, None);
    let rendered = record.render();
    assert!(!rendered.contains("worktree") && !rendered.contains("isolation"));
    assert_eq!(harness.child_root(&child), fixture.work.to_str().expect("utf-8"));
    assert!(runner.seen.borrow().iter().all(|(told, _)| told == "go"));
}

#[test]
fn a_child_of_a_parent_rooted_in_a_subdirectory_works_in_the_same_subdirectory_of_its_worktree() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let service = fixture.work.join("svc");
    fs::create_dir_all(&service).expect("a service directory");
    fs::write(service.join("app.txt"), "the service\n").expect("a service file");
    fixture.git(&fixture.work, &["add", "."]);
    fixture.git(&fixture.work, &["commit", "-q", "-m", "service"]);
    let harness = Harness::rooted_at(WorkspaceRoot::new(service.to_str().expect("a utf-8 fixture")).expect("absolute"));
    let host = harness.host();
    let start = harness.child_session_start();
    let process = fixture.process();
    let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start)
        .with_worktrees(Some(&process), Some(fixture.agent_home()));
    let runner = Working::writing("notes.txt");

    let answer = parse(&block_on(runtime.execute_owned(
        &runner,
        &harness.access(&start),
        &mut command(json!({"create": {
            "name": "scout", "mode": "one_off", "prompt": "take notes", "isolation": "worktree"
        }})),
        options("subdirectory-create"),
    )));

    assert_eq!(answer["ok"], true, "{answer}");
    let child = session(answer["child_id"].as_str().expect("the child"));
    let worktree = &answer["requested"]["worktree"];
    let path = PathBuf::from(worktree["path"].as_str().expect("a kept worktree"));
    let child_root = path.join("svc");
    // The child's session, and so its file tools, are rooted in the same
    // subdirectory of its worktree its parent works in.
    assert_eq!(harness.child_root(&child), child_root.to_str().expect("utf-8"));
    let (told, root) = runner.seen.borrow()[0].clone();
    assert_eq!(root, child_root.to_str().expect("utf-8"));
    assert!(child_root.join("app.txt").is_file());
    assert!(child_root.join("notes.txt").is_file());
    // Changes are named as git names them, from the worktree's top.
    assert_eq!(worktree["changed_files"], json!(["svc/notes.txt"]), "{answer}");
    // The mapping runs root to root, so a relative path in the task names the
    // same file for the child as it did for its parent.
    assert!(
        told.contains(&format!(
            "A path under {}/ in your task means the same path under {}/,",
            service.display(),
            child_root.display()
        )),
        "{told}"
    );
    assert!(
        told.contains(&format!(
            "the rest of that checkout is mirrored under {}.",
            path.display()
        )),
        "{told}"
    );
    assert!(
        told.contains(&format!("Your workspace root is {}", child_root.display())),
        "{told}"
    );
}

#[test]
fn a_replayed_run_reports_the_same_worktree_as_its_first_answer() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let harness = Harness::rooted_at(fixture.work_root());
    let host = harness.host();
    let start = harness.child_session_start();
    let process = fixture.process();
    let runner = Working::writing("result.txt");
    let run = request(json!({"action": "run", "task": "write it", "isolation": "worktree"}));
    let opts = options("replayed-run");
    let answer = || {
        let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start)
            .with_worktrees(Some(&process), Some(fixture.agent_home()));
        let result = block_on(runtime.execute_managed(&runner, &run, &opts, false, &harness.access(&start)))
            .expect("the run answers");
        parse(&result.body)
    };

    let first = answer();
    let replayed = answer();

    assert_eq!(runner.turns.get(), 1, "the replay ran nothing");
    assert_eq!(first["worktree"]["changed_files"], json!(["result.txt"]), "{first}");
    assert_eq!(replayed["worktree"], first["worktree"], "{replayed}");
}

/// A child turn that commits its answer and then never returns, as a host
/// that stopped right after the commit leaves it.
#[derive(Default)]
struct CommitsThenStops {
    committed: Cell<bool>,
}

#[async_trait(?Send)]
impl ChildRunner for CommitsThenStops {
    async fn run(
        &self,
        turn: &mut TurnContext<'_>,
        message: QueuedMessage,
        _admission: AdmissionSnapshot,
        _cancel: &CancelToken,
        _communication: &mut Option<Box<dyn LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        let work = turn.active_work_id().expect("admitted work").clone();
        turn.commit(
            &work,
            AssistantHistoryTurn::new(UserTurn::new(message.content), "done").into(),
            TurnUsage {
                total_input_tokens: 1,
                total_output_tokens: 1,
            },
        )
        .await
        .map_err(|_| ServiceError::ProviderFailed)?;
        self.committed.set(true);
        std::future::pending().await
    }
}

#[test]
fn a_one_off_child_that_recovery_finishes_has_its_unchanged_worktree_removed() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let branches_before = fixture.branches();
    let harness = Harness::rooted_at(fixture.work_root());
    let host = harness.host();
    let start = harness.child_session_start();
    let process = fixture.process();
    let access = harness.access(&start);
    let stopping = CommitsThenStops::default();
    let reservations_before = block_on(trogonai_harness_session::listing::list(&harness.store, &host)).len();
    {
        // The first host runs the child until its answer is committed, then
        // goes away without settling anything.
        let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start)
            .with_worktrees(Some(&process), Some(fixture.agent_home()));
        let mut create = command(json!({"create": {
            "name": "reader", "mode": "one_off", "prompt": "look around", "isolation": "worktree"
        }}));
        let mut running = std::pin::pin!(runtime.execute_owned(&stopping, &access, &mut create, options("c1")));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        for _ in 0..1_000 {
            if stopping.committed.get() {
                break;
            }
            assert!(
                running.as_mut().poll(&mut context).is_pending(),
                "the turn never returns"
            );
        }
        assert!(stopping.committed.get(), "the child committed its answer");
    }
    let sessions = block_on(trogonai_harness_session::listing::list(&harness.store, &host));
    assert_eq!(sessions.len(), reservations_before + 1, "one child was made");
    let child = sessions
        .iter()
        .map(|summary| summary.id.clone())
        .find(|id| id.as_str() != ROOT)
        .expect("the child");
    let recorded = block_on(harness.store.read_control(&child))
        .expect("the record reads")
        .expect("the child has one")
        .worktree
        .expect("an isolated child");
    assert!(recorded.path.is_dir(), "the stopped host left its worktree");

    // The next host's first command runs the restart's recovery pass.
    let runtime = Runtime::new(&harness.store, &host, session(ROOT), &Authority, &start)
        .with_worktrees(Some(&process), Some(fixture.agent_home()));
    let inspected = parse(&block_on(runtime.execute_owned(
        &Working::default(),
        &access,
        &mut command(json!({"inspect": {"id": child.as_str(), "sections": ["status"]}})),
        options("after-restart"),
    )));

    assert_eq!(inspected["ok"], true, "{inspected}");
    assert!(!recorded.path.exists(), "the unchanged worktree is gone");
    assert_eq!(fixture.branches(), branches_before);
    let record = block_on(harness.store.read_control(&child))
        .expect("the record reads")
        .expect("the child has one");
    assert_eq!(record.state, trogonai_harness_subagent::lifecycle::State::Completed);
    assert!(record.worktree.expect("still recorded").removed);
}
