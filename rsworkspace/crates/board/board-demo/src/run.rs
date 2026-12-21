//! One run of the demo: queue a Board task and wait for the agent to answer it.

use std::collections::BTreeMap;
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use tokio::process::{Child, Command};
use trogon_std::env::{ReadEnv, SystemEnv};

use crate::board::{self, LocalBoard};
use crate::constants::{
    CHANNEL, CODENAME_LABEL, LOG_TAIL_LINES, MODEL, NONCE_PREFIX, NOTES_FILE, POLL, SANDBOX_EXEC, STOP_GRACE,
};
use crate::model::{self, Seen};
use crate::seal;

/// What one run needs.
#[derive(Debug, Clone)]
pub struct RunSettings {
    pub nats_url: String,
    /// Where `acp-host`, `board-acp-worker` and `trogonai-agent` are.
    pub bin_dir: PathBuf,
    pub timeout: Duration,
}

/// What the run showed.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub task: String,
    pub state: String,
    pub answers: Vec<String>,
    pub seen: Seen,
    pub nonce: String,
    pub codename: String,
    pub run_dir: PathBuf,
}

impl Outcome {
    /// Check the outcome: the task completed with an answer that carries the
    /// run's nonce and the codename from the workspace notes.
    pub fn verify(&self) -> Result<()> {
        if self.state != "completed" {
            bail!("the task ended {} instead of completed", self.state);
        }
        let token = format!("{NONCE_PREFIX}{}", self.nonce);
        let Some(answer) = self.answers.iter().find(|answer| answer.contains(&token)) else {
            bail!("no answer carries the run's task id {token}: {:?}", self.answers);
        };
        if !answer.contains(&self.codename) {
            bail!(
                "the answer lacks the codename {} from {NOTES_FILE} (read_file offered: {})",
                self.codename,
                self.seen.read_file_offered
            );
        }
        Ok(())
    }
}

/// A child process with its log file.
struct Running {
    name: &'static str,
    child: Child,
    log: PathBuf,
}

impl Running {
    fn spawn(
        name: &'static str,
        program: &Path,
        args: &[&str],
        env: &BTreeMap<String, String>,
        logs: &Path,
    ) -> Result<Self> {
        let log = logs.join(format!("{name}.log"));
        let file = std::fs::File::create(&log)?;
        let child = Command::new(program)
            .args(args)
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(file.try_clone()?)
            .stderr(file)
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("start {}; run `mise run demo:init` first", program.display()))?;
        Ok(Self { name, child, log })
    }

    /// Ask the child to stop, then kill it after a grace period. `acp-host`
    /// stops its agent on a terminate signal.
    async fn stop(mut self) {
        if let Some(pid) = self.child.id() {
            let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).status().await;
        }
        if tokio::time::timeout(STOP_GRACE, self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
        }
    }
}

/// Run the demo and report what happened. The caller removes `run_dir`.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "the demo narrates its progress to the person running it")
)]
pub async fn run(settings: &RunSettings) -> Result<Outcome> {
    let started = Instant::now();
    let step = |text: &str| println!("[{:>5.1}s] {text}", started.elapsed().as_secs_f64());
    let id = ulid::Ulid::generate().to_string().to_lowercase();
    let run_dir = std::env::temp_dir().join(format!("trogonai-demo-{id}"));
    std::fs::create_dir_all(&run_dir)?;
    let run_dir = std::fs::canonicalize(&run_dir)?;
    let dirs = Dirs {
        home: run_dir.join("home"),
        workspace: run_dir.join("workspace"),
        logs: run_dir.join("logs"),
    };
    for dir in [&dirs.home, &dirs.workspace, &dirs.logs] {
        std::fs::create_dir_all(dir)?;
    }
    let codename = format!("cobalt-{}", &id[id.len() - 6..]);
    std::fs::write(
        dirs.workspace.join(NOTES_FILE),
        format!("# Release notes\n\n{CODENAME_LABEL}{codename}\n"),
    )?;

    let seen = Arc::new(Mutex::new(Seen::default()));
    let model_url = model::serve(seen.clone()).await?;
    write_agent_settings(&dirs.home, &model_url)?;
    step(&format!(
        "Scripted model on {model_url}; agent HOME {}",
        dirs.home.display()
    ));

    let nats = async_nats::connect(&settings.nats_url).await.with_context(|| {
        format!(
            "connect to NATS at {}; start it with `mise run demo:up`",
            settings.nats_url
        )
    })?;
    let local = Box::pin(board::serve(nats, format!("demo-{}", ulid::Ulid::generate()))).await?;
    let board_id = format!("brd_{id}");
    local.create_board(&board_id, "Demo").await?;
    step(&format!("Board gateway on {} with board {board_id}", local.endpoint));

    let run = Run {
        settings,
        prefix: format!("demo{id}"),
        dirs,
    };
    let host = run.start_host()?;
    step(&format!("acp-host serving trogonai-agent on ACP prefix {}", run.prefix));

    let task_text =
        format!("Read {NOTES_FILE} in your workspace and report the release codename. Task id: {NONCE_PREFIX}{id}.");
    let result = match local.queue_task(&board_id, &task_text).await {
        Ok(task) => {
            step(&format!("Queued task {task} on #{CHANNEL}: {task_text}"));
            run.drive(&local, &board_id, &task, &step)
                .await
                .map(|(state, answers)| (task, state, answers))
        }
        Err(error) => Err(error),
    };
    let (host_name, host_log) = (host.name, host.log.clone());
    host.stop().await;
    if !completed(result.as_ref().ok().map(|(_, state, _)| state.as_str())) {
        print_log_tail(host_name, &host_log);
    }
    let (task, state, answers) = result?;
    let seen = seen.lock().map(|seen| seen.clone()).unwrap_or_default();
    Ok(Outcome {
        task,
        state,
        answers,
        seen,
        nonce: id,
        codename,
        run_dir,
    })
}

/// The run's directories: the agent's `HOME`, its workspace, and the logs.
struct Dirs {
    home: PathBuf,
    workspace: PathBuf,
    logs: PathBuf,
}

/// What `acp-host` and the worker share in one run.
struct Run<'a> {
    settings: &'a RunSettings,
    prefix: String,
    dirs: Dirs,
}

impl Run<'_> {
    /// The sealed environment of a child: the run's NATS and ACP prefix, logs
    /// in the run directory, and `extra`.
    fn child_env(&self, extra: &[(&str, String)]) -> BTreeMap<String, String> {
        let mut vars = vec![
            ("NATS_URL", self.settings.nats_url.clone()),
            // The demo's NATS listens on loopback only.
            ("NATS_TLS_DISABLED", "true".to_owned()),
            ("TROGON_LOG_DIR", self.dirs.logs.display().to_string()),
            ("ACP_PREFIX", self.prefix.clone()),
        ];
        vars.extend_from_slice(extra);
        seal::sealed_env(&self.dirs.home, &vars)
    }

    /// Start `acp-host` with the agent under the sealed environment.
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            debug_remnants,
            reason = "the demo tells the person running it how the agent is sealed"
        )
    )]
    fn start_host(&self) -> Result<Running> {
        let profile = seatbelt_available().then(|| {
            let real_home = SystemEnv.var_os("HOME").map(PathBuf::from).unwrap_or_default();
            seal::seatbelt_profile(&real_home)
        });
        println!(
            "        {}",
            if profile.is_some() {
                "Agent runs under Seatbelt: loopback-only network, no reads of ~/.ssh, ~/.config/gh, ..."
            } else {
                "Seatbelt is not available here; the agent is sealed by environment only"
            }
        );
        let agent = self.settings.bin_dir.join("trogonai-agent");
        let env = self.child_env(&[
            ("ACP_HOST_AGENT", seal::agent_spec(&agent, MODEL, profile.as_deref())?),
            ("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1".to_owned()),
            ("TROGONAI_AGENT_AUTO_UPGRADE", "0".to_owned()),
        ]);
        seal::check_sealed(&env, &self.dirs.home, &[])?;
        Running::spawn(
            "acp-host",
            &self.settings.bin_dir.join("acp-host"),
            &[],
            &env,
            &self.dirs.logs,
        )
    }

    /// Start the worker, which waits for `acp-host` to serve, and wait for
    /// the task to end.
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            debug_remnants,
            reason = "the demo points the person running it at a failed worker's log"
        )
    )]
    async fn drive(
        &self,
        local: &LocalBoard,
        board_id: &str,
        task: &str,
        step: &impl Fn(&str),
    ) -> Result<(String, Vec<String>)> {
        let env = self.child_env(&[
            ("BOARD_ENDPOINT", local.endpoint.clone()),
            ("BOARD_TOKEN", local.token.clone()),
            ("RUST_LOG", "info".to_owned()),
        ]);
        seal::check_sealed(&env, &self.dirs.home, &["BOARD_TOKEN"])?;
        let workspace = self.dirs.workspace.display().to_string();
        let host_wait = humantime::format_duration(self.settings.timeout).to_string();
        let args = [
            "--board",
            board_id,
            "--channel",
            CHANNEL,
            "--cwd",
            &workspace,
            "--lease",
            "30s",
            "--wait",
            "2s",
            "--host-wait",
            &host_wait,
        ];
        let program = self.settings.bin_dir.join("board-acp-worker");
        let logs = &self.dirs.logs;
        let deadline = Instant::now() + self.settings.timeout;
        let mut worker = Running::spawn("worker", &program, &args, &env, logs)?;
        let mut announced = String::new();
        let ended = loop {
            if Instant::now() > deadline {
                break Err(anyhow::anyhow!(
                    "the task did not end within {:?} (see {})",
                    self.settings.timeout,
                    logs.join("worker.log").display()
                ));
            }
            if let Some(status) = worker.child.try_wait()? {
                break Err(anyhow::anyhow!(
                    "the worker exited before the task ended: {status} (see {})",
                    logs.join("worker.log").display()
                ));
            }
            // Bound the read by what is left of the budget, so a stalled
            // read still reaches the deadline check and the cleanup below.
            let remaining = deadline.saturating_duration_since(Instant::now());
            let thread = match tokio::time::timeout(remaining, local.thread(board_id, task)).await {
                Ok(Ok(thread)) => thread,
                Ok(Err(err)) => break Err(err),
                Err(_) => continue,
            };
            let state = thread
                .task
                .as_option()
                .map(|task| task.state.clone())
                .unwrap_or_default();
            if state != announced {
                step(&format!("Task is {state}"));
                announced = state.clone();
            }
            if matches!(state.as_str(), "completed" | "failed" | "blocked") {
                // The first message is the task itself; the rest are answers.
                let answers = thread
                    .messages
                    .iter()
                    .skip(1)
                    .filter_map(|message| message.content.as_option())
                    .map(|content| content.markdown.clone())
                    .collect();
                break Ok((state, answers));
            }
            tokio::time::sleep(POLL).await;
        };
        let (name, log) = (worker.name, worker.log.clone());
        worker.stop().await;
        if !completed(ended.as_ref().ok().map(|(state, _)| state.as_str())) {
            print_log_tail(name, &log);
        }
        ended
    }
}

/// Whether the task completed, the only end that needs no
/// child log to explain it.
fn completed(state: Option<&str>) -> bool {
    state == Some("completed")
}

/// Print the end of a child's log, so a failed run shows why the child
/// failed where the run's output is all there is (CI keeps no run directory).
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "the demo shows a failed child's log to the person running it"
    )
)]
fn print_log_tail(name: &str, log: &Path) {
    match std::fs::read(log) {
        Ok(bytes) => eprintln!(
            "--- last lines of {name}.log ({}) ---\n{}\n--- end of {name}.log ---",
            log.display(),
            log_tail(&String::from_utf8_lossy(&bytes), LOG_TAIL_LINES)
        ),
        Err(error) => eprintln!("{name} log {} is unreadable: {error}", log.display()),
    }
}

/// The last `lines` lines of `text`, marking any it leaves out.
fn log_tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    let skipped = all.len().saturating_sub(lines);
    let tail = all.get(skipped..).unwrap_or_default().join("\n");
    if skipped == 0 {
        tail
    } else {
        format!("[{skipped} earlier lines left out]\n{tail}")
    }
}

fn seatbelt_available() -> bool {
    cfg!(target_os = "macos") && Path::new(SANDBOX_EXEC).exists()
}

/// The agent's `settings.json`.
#[derive(Serialize)]
struct AgentSettings<'a> {
    provider: &'a str,
    models: BTreeMap<&'a str, &'a str>,
    context: bool,
    session_titles: bool,
    providers: BTreeMap<&'a str, ProviderSettings<'a>>,
}

/// One provider in the agent's settings.
#[derive(Serialize)]
struct ProviderSettings<'a> {
    protocol: &'a str,
    base_url: &'a str,
    auth: ProviderAuth<'a>,
}

/// How the agent authenticates to a provider.
#[derive(Serialize)]
struct ProviderAuth<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
}

/// The agent's settings: the scripted model, and nothing else.
fn write_agent_settings(home: &Path, model_url: &str) -> Result<()> {
    let profile = home.join(".trogonai-agent");
    std::fs::create_dir_all(&profile)?;
    #[cfg(unix)]
    std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o700))?;
    let settings = AgentSettings {
        provider: "demo",
        models: BTreeMap::from([("demo", MODEL)]),
        context: false,
        session_titles: false,
        providers: BTreeMap::from([(
            "demo",
            ProviderSettings {
                protocol: "openai-chat-completions",
                base_url: model_url,
                auth: ProviderAuth { kind: "none" },
            },
        )]),
    };
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(profile.join("settings.json"))?;
    file.write_all(&serde_json::to_vec_pretty(&settings)?)?;
    Ok(())
}

#[cfg(test)]
mod tests;
