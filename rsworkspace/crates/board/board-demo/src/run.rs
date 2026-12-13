//! One run of the demo: queue a Board task and wait for the agent to answer it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::json;
use tokio::process::{Child, Command};

use crate::board::{self, CHANNEL, LocalBoard};
use crate::model::{self, CODENAME_LABEL, MODEL, NONCE_PREFIX, NOTES_FILE, Seen};
use crate::seal;

/// How often the demo looks at the task while it runs.
const POLL: Duration = Duration::from_millis(500);
/// How many times the worker may be started; it exits when the agent is not
/// serving yet, and is started again.
const WORKER_STARTS: u32 = 20;
/// How long a stopped child has to exit before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(5);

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
    let local = board::serve(nats, format!("demo-{}", ulid::Ulid::generate())).await?;
    let board_id = format!("brd-{id}");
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
    let task = local.queue_task(&board_id, &task_text).await?;
    step(&format!("Queued task {task} on #{CHANNEL}: {task_text}"));

    let result = run.drive(&local, &board_id, &task, &step).await;
    host.stop().await;
    let (state, answers) = result?;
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
    fn start_host(&self) -> Result<Running> {
        let profile = seatbelt_available().then(|| {
            let real_home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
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
            ("ACP_HOST_AGENT", seal::agent_spec(&agent, MODEL, profile.as_deref())),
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

    /// Start the worker and wait for the task to end, starting the worker
    /// again while the agent is not serving yet.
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
        ];
        let program = self.settings.bin_dir.join("board-acp-worker");
        let logs = &self.dirs.logs;
        let deadline = Instant::now() + self.settings.timeout;
        let mut worker: Option<Running> = None;
        let mut starts = 0;
        let mut announced = String::new();
        let ended = loop {
            if Instant::now() > deadline {
                break Err(anyhow::anyhow!(
                    "the task did not end within {:?}",
                    self.settings.timeout
                ));
            }
            let exited = match worker.as_mut() {
                Some(running) => running.child.try_wait()?.is_some(),
                None => true,
            };
            if exited {
                if starts == WORKER_STARTS {
                    break Err(anyhow::anyhow!(
                        "board-acp-worker kept exiting; see {}",
                        logs.join("worker.log").display()
                    ));
                }
                starts += 1;
                worker = Some(Running::spawn("worker", &program, &args, &env, logs)?);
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
        if let Some(worker) = worker {
            if ended.is_err() {
                eprintln!("{} log: {}", worker.name, worker.log.display());
            }
            worker.stop().await;
        }
        ended
    }
}

fn seatbelt_available() -> bool {
    cfg!(target_os = "macos") && Path::new(seal::SANDBOX_EXEC).exists()
}

/// The agent's settings: the scripted model, and nothing else.
fn write_agent_settings(home: &Path, model_url: &str) -> Result<()> {
    let profile = home.join(".trogonai-agent");
    std::fs::create_dir_all(&profile)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o700))?;
    }
    let settings = json!({
        "provider": "demo",
        "models": { "demo": MODEL },
        "context": false,
        "session_titles": false,
        "providers": { "demo": {
            "protocol": "openai-chat-completions",
            "base_url": model_url,
            "auth": { "type": "none" },
        } },
    });
    std::fs::write(profile.join("settings.json"), serde_json::to_vec_pretty(&settings)?)?;
    Ok(())
}

#[cfg(test)]
mod tests;
