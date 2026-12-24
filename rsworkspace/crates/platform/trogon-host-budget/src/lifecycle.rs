//! The daemon starts and owns the command. Losing the client starts cleanup.
//!
//! Backends, by how they know the whole family is gone:
//! - `cgroup` (Linux): the command runs in its own systemd user scope; `cgroup.kill`
//!   stops every descendant and the scope's cgroup disappearing is the receipt. No
//!   `/proc` lookups, so it works under `hidepid`.
//! - `supervisor` (Linux): the repository's command supervisor holds the root before
//!   it executes and reports `family_absent`.
//! - `process-group` (macOS): the daemon owns the command's process group.
use crate::constants;
use crate::protocol::{self, ClientMsg, Reader};
use crate::server::Lease;
use anyhow::Context;
#[cfg(not(target_os = "linux"))]
use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
#[cfg(target_os = "linux")]
use sandbox_command_supervisor::protocol::{self as supervisor, CommandWire, EventWire, ExecutionId};
#[cfg(target_os = "linux")]
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Isolation {
    /// Linux: `cgroup` when systemd user scopes work, else `supervisor`. Elsewhere `process-group`.
    #[default]
    Auto,
    Cgroup,
    Supervisor,
    ProcessGroup,
}

impl Isolation {
    pub fn resolve(self) -> anyhow::Result<Self> {
        let linux = cfg!(target_os = "linux");
        match self {
            Isolation::Auto if !linux => Ok(Isolation::ProcessGroup),
            Isolation::Auto if systemd_scopes_work() => Ok(Isolation::Cgroup),
            Isolation::Auto => Ok(Isolation::Supervisor),
            Isolation::Cgroup | Isolation::Supervisor if !linux => {
                anyhow::bail!("{self:?} isolation needs Linux")
            }
            Isolation::ProcessGroup if linux => {
                anyhow::bail!("on Linux use cgroup or supervisor isolation")
            }
            other => Ok(other),
        }
    }
}

fn systemd_scopes_work() -> bool {
    std::process::Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A shell's view of how the command ended: its code, or 128 + the signal.
pub(crate) fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

pub async fn run(lease: &mut Lease, endpoint: &Path, client: &mut Reader) -> anyhow::Result<(i32, bool)> {
    match lease.isolation() {
        #[cfg(target_os = "linux")]
        Isolation::Cgroup => run_cgroup(lease, endpoint, client).await,
        #[cfg(target_os = "linux")]
        Isolation::Supervisor | Isolation::Auto => run_supervisor(lease, endpoint, client).await,
        #[cfg(not(target_os = "linux"))]
        _ => run_process_group(lease, endpoint, client).await,
        #[cfg(target_os = "linux")]
        Isolation::ProcessGroup => anyhow::bail!("process-group isolation is macOS-only"),
    }
}

#[cfg(target_os = "linux")]
fn scope_cgroup(pid: u32, unit: &str) -> Option<std::path::PathBuf> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let path = text.lines().find_map(|l| l.strip_prefix("0::"))?;
    path.ends_with(&format!("/{unit}.scope")).then(|| cgroup_dir(path))
}

/// The directory of the cgroup systemd names `control_group`.
#[cfg(target_os = "linux")]
fn cgroup_dir(control_group: &str) -> std::path::PathBuf {
    Path::new("/sys/fs/cgroup").join(control_group.trim_start_matches('/'))
}

/// Waits for every cgroup to empty, for at most [`constants::SCOPE_EMPTY_TIMEOUT`].
/// Returns one still populated after that.
#[cfg(target_os = "linux")]
async fn wait_gone(cgroups: &[std::path::PathBuf]) -> Result<(), &Path> {
    let deadline = Instant::now() + constants::SCOPE_EMPTY_TIMEOUT;
    while let Some(left) = cgroups.iter().find(|cg| !cgroup_gone(cg)) {
        if Instant::now() > deadline {
            return Err(left);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn cgroup_gone(cgroup: &Path) -> bool {
    match std::fs::read_to_string(cgroup.join("cgroup.events")) {
        Ok(events) => events.lines().any(|l| l == "populated 0"),
        // systemd removed the empty scope.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        // Anything else proves nothing: keep waiting, and keep the lease held if it never clears.
        Err(_) => false,
    }
}

/// The start of every scope name a daemon on `socket` gives its commands. The socket's
/// lock admits one daemon at a time, so at startup every scope with this prefix is a
/// dead predecessor's, while daemons on other sockets keep theirs.
pub fn scope_prefix(socket: &Path) -> String {
    // FNV-1a, which unlike `DefaultHasher` stays the same across builds, so an upgraded
    // daemon still finds the scopes the old one left.
    let hash = socket
        .as_os_str()
        .as_bytes()
        .iter()
        .fold(constants::FNV_OFFSET, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(constants::FNV_PRIME)
        });
    format!("host-budget-{hash:016x}-")
}

/// Elsewhere no command runs in a scope.
#[cfg(not(target_os = "linux"))]
pub async fn leftover_scopes(_: &str) -> std::collections::HashMap<String, std::path::PathBuf> {
    Default::default()
}

/// The cgroups of the scopes named `prefix*`, by unit: at startup, the commands a
/// previous daemon on this socket left running.
#[cfg(target_os = "linux")]
pub async fn leftover_scopes(prefix: &str) -> std::collections::HashMap<String, std::path::PathBuf> {
    let listed = tokio::process::Command::new("systemctl")
        .args(["--user", "show", "--property=ControlGroup", "--value", "--"])
        .arg(format!("{prefix}*.scope"))
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .await;
    let Ok(listed) = listed else {
        tracing::warn!("cannot list leftover scopes: systemctl did not start");
        return Default::default();
    };
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|l| {
            let unit = l.rsplit('/').next()?.strip_suffix(".scope")?;
            Some((unit.to_owned(), cgroup_dir(l)))
        })
        .collect()
}

/// Stops the commands in `cgroups`, which nobody reclaimed, and waits for them to be
/// gone. Nobody waits for their result, and they would hold memory and Cargo's build
/// lock that no lease accounts for.
#[cfg(target_os = "linux")]
pub async fn stop_scopes(cgroups: &[std::path::PathBuf]) {
    for cgroup in cgroups {
        tracing::info!(cgroup = %cgroup.display(), "stopping a command a previous daemon left running");
        // A scope that emptied after the listing has no `cgroup.kill` left to write.
        let _ = std::fs::write(cgroup.join("cgroup.kill"), "1");
    }
    if let Err(left) = wait_gone(cgroups).await {
        tracing::warn!(cgroup = %left.display(), "a previous daemon's command is still running");
    }
}

/// Serves a lease reclaimed after a restart: a previous daemon started its command in
/// `cgroup`, and the launcher records the command's exit code in `exit_file`
/// ([`crate::attachment::exec`]). Returns like [`run`].
#[cfg(target_os = "linux")]
pub async fn adopt(
    lease: &mut Lease,
    cgroup: &Path,
    exit_file: &Path,
    client: &mut Reader,
) -> anyhow::Result<(i32, bool)> {
    lease.in_cgroup(cgroup.to_owned());
    // The launcher leads the command's process group, as under `run_cgroup`.
    let leader = scope_leader(cgroup);
    if let Some(pid) = leader {
        lease.started(pid);
    }
    lease.retain_on_failure();
    let mut connected = true;
    while connected && !cgroup_gone(cgroup) {
        tokio::select! {
            () = tokio::time::sleep(constants::ADOPTED_POLL) => {}
            signal = client_signal(client) => match signal {
                Some(signal) => {
                    if let Some(pid) = leader {
                        crate::host::kill_group(pid, signal);
                    }
                }
                None => {
                    connected = false;
                    kill_scope(cgroup, leader);
                }
            },
        }
    }
    if wait_gone(&[cgroup.to_owned()]).await.is_err() {
        anyhow::bail!(
            "{} still populated after {:?}",
            cgroup.display(),
            constants::SCOPE_EMPTY_TIMEOUT
        );
    }
    lease.confirm_absent();
    let code = std::fs::read_to_string(exit_file)
        .ok()
        .and_then(|c| c.trim().parse().ok());
    let _ = std::fs::remove_file(exit_file);
    match code {
        Some(code) => Ok((code, connected)),
        None if !connected => Ok((0, false)),
        None => anyhow::bail!("the command's launcher was killed before it recorded the exit code"),
    }
}

/// Only cgroup isolation leaves commands to reclaim, and the daemon offers none elsewhere.
#[cfg(not(target_os = "linux"))]
pub async fn adopt(_: &mut Lease, _: &Path, _: &Path, _: &mut Reader) -> anyhow::Result<(i32, bool)> {
    anyhow::bail!("reclaiming needs cgroup isolation")
}

/// Kills every process in `cgroup`. A failed write leaves the family running, so the
/// root's group `pid` is killed instead: otherwise a long command would hold its lease
/// with no client and no deadline.
#[cfg(target_os = "linux")]
fn kill_scope(cgroup: &Path, pid: Option<u32>) {
    if std::fs::write(cgroup.join("cgroup.kill"), "1").is_err()
        && !cgroup_gone(cgroup)
        && let Some(pid) = pid
    {
        crate::host::kill_group(pid, libc::SIGKILL);
    }
}

/// The process leading its own group in `cgroup`: the launcher of the scope's command.
#[cfg(target_os = "linux")]
fn scope_leader(cgroup: &Path) -> Option<u32> {
    let procs = std::fs::read_to_string(cgroup.join("cgroup.procs")).ok()?;
    procs.lines().filter_map(|l| l.parse::<u32>().ok()).find(|&pid| {
        rustix::process::Pid::from_raw(pid as i32)
            .and_then(|p| rustix::process::getpgid(Some(p)).ok())
            .is_some_and(|group| group.as_raw_nonzero().get() as u32 == pid)
    })
}

#[cfg(target_os = "linux")]
async fn run_cgroup(lease: &mut Lease, endpoint: &Path, client: &mut Reader) -> anyhow::Result<(i32, bool)> {
    let unit = lease.scope_unit();
    let exit_file = lease.exit_file(&unit).context("no directory for exit codes")?;
    let mut cmd = tokio::process::Command::new("systemd-run");
    cmd.args(["--user", "--scope", "--quiet", "--collect"])
        .arg(format!("--unit={unit}"));
    if let Some(mb) = lease.memory_high_mb() {
        cmd.arg(format!("--property=MemoryHigh={mb}M"));
    }
    // systemd-run moves itself into the scope, then execs the helper, which execs the
    // command: the root never runs outside its cgroup. Its own process group lets
    // terminal signals reach the job the way a shell would deliver them.
    cmd.arg("--")
        .arg(self_exe()?)
        .arg("--attach-stdio")
        .arg(endpoint)
        .arg("--exit-file")
        .arg(&exit_file)
        .process_group(0);
    let mut child = cmd.spawn().context("start systemd-run")?;
    let pid = child.id().context("missing child pid")?;
    lease.started(pid);
    lease.retain_on_failure();

    let deadline = Instant::now() + Duration::from_secs(10);
    let cgroup = loop {
        if let Some(cg) = scope_cgroup(pid, &unit) {
            break cg;
        }
        if let Some(status) = child.try_wait()? {
            // It never reached the scope, so nothing of the command can be running.
            lease.confirm_absent();
            anyhow::bail!("systemd-run exited ({status}) before its scope appeared");
        }
        if Instant::now() > deadline {
            crate::host::kill_group(pid, libc::SIGKILL);
            child.wait().await?;
            lease.confirm_absent();
            anyhow::bail!("scope {unit} did not appear within 10 s");
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    lease.in_cgroup(cgroup.clone());
    let kill_all = || kill_scope(&cgroup, Some(pid));

    let mut connected = true;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status?,
            signal = client_signal(client), if connected => match signal {
                // The root is unreaped, so its pid still names this process group.
                Some(signal) => crate::host::kill_group(pid, signal),
                None => { connected = false; kill_all(); }
            },
        }
    };
    if let Some(peak) = crate::host::cgroup_mb(&cgroup, "memory.peak") {
        lease.record_peak(peak);
    }
    // Nothing the command started may outlive its lease.
    kill_all();
    if wait_gone(std::slice::from_ref(&cgroup)).await.is_err() {
        anyhow::bail!(
            "scope {unit} still populated after {:?}",
            constants::SCOPE_EMPTY_TIMEOUT
        );
    }
    lease.confirm_absent();
    // This daemon collected the code itself.
    let _ = std::fs::remove_file(&exit_file);
    Ok((exit_code(status), connected))
}

async fn client_signal(client: &mut Reader) -> Option<i32> {
    match protocol::recv(client).await {
        Ok(Some(ClientMsg::Signal { signal })) if matches!(signal, libc::SIGINT | libc::SIGTERM) => Some(signal),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
async fn run_supervisor(lease: &mut Lease, endpoint: &Path, client: &mut Reader) -> anyhow::Result<(i32, bool)> {
    let execution = ExecutionId::new(lease.id.to_string())?;
    let exe = self_exe()?;
    let argv = vec![
        exe.to_str().context("non-UTF8 executable path")?.to_owned(),
        "--attach-stdio".into(),
        endpoint.to_str().context("non-UTF8 endpoint")?.to_owned(),
    ];
    let mut helper = tokio::process::Command::new(exe)
        .args(["--execution-id", execution.as_str()])
        .env_clear()
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let mut input = helper.stdin.take();
    let mut events = BufReader::new(helper.stdout.take().context("missing supervisor output")?).lines();
    let mut sequence = 0;
    let mut connected = true;
    let mut released = false;
    let mut absent = false;
    let mut failure = None;
    let mut early_signal = None;
    let result = async {
        loop {
            let frame = tokio::select! {
                biased;
                signal = client_signal(client), if connected => {
                    if let Some(signal) = signal && released {
                        sequence += 1;
                        let command = CommandWire::Signal {
                            execution_id: execution.clone(), request_id: sequence, signal,
                        };
                        write_control(&mut input, &command).await?;
                    } else {
                        early_signal = signal;
                        connected = false;
                        drop(input.take()); // Control EOF drains even a held root.
                    }
                    continue;
                }
                line = events.next_line() => line?,
            };
            let Some(frame) = frame else {
                if !connected && !released {
                    break Ok((early_signal.map_or(0, |s| 128 + s), early_signal.is_some()));
                }
                anyhow::bail!("supervisor exited before confirming family_absent");
            };
            let command = match supervisor::decode_event(frame.as_bytes())?.into_wire() {
                EventWire::Hello { version, .. } if connected => CommandWire::Init {
                    version,
                    execution_id: execution.clone(),
                    argv: argv.clone(),
                    env: Default::default(),
                    cwd: None,
                    timeout_ms: None,
                    release_timeout_ms: None,
                },
                EventWire::Ready { root, .. } if connected => {
                    lease.started(root.pid);
                    lease.retain_on_failure();
                    released = true;
                    CommandWire::Release {
                        execution_id: execution.clone(),
                    }
                }
                EventWire::RootExited { .. } if connected => {
                    sequence += 1;
                    CommandWire::Signal {
                        execution_id: execution.clone(),
                        request_id: sequence,
                        signal: libc::SIGKILL,
                    }
                }
                EventWire::FamilyAbsent {
                    root_exit_code,
                    root_signal,
                    ..
                } => {
                    absent = true;
                    if input.is_some() {
                        write_control(
                            &mut input,
                            &CommandWire::Acknowledge {
                                execution_id: execution.clone(),
                            },
                        )
                        .await?;
                    }
                    if let Some(signal) = early_signal {
                        break Ok((128 + signal, true));
                    }
                    if !connected {
                        break Ok((0, false));
                    }
                    let exit = root_exit_code.or_else(|| root_signal.map(|signal| 128 + signal));
                    let code = exit.with_context(|| {
                        format!(
                            "supervisor could not launch the command: {}",
                            failure.as_deref().unwrap_or("no root exit status")
                        )
                    })?;
                    break Ok((code, true));
                }
                EventWire::Error { code, .. } => {
                    failure = Some(code.to_string());
                    tracing::warn!(%code, "supervisor error");
                    continue;
                }
                EventWire::Output { data, .. } => {
                    // Attached workloads write directly to the caller. This is helper output.
                    std::io::stderr().write_all(&data)?;
                    continue;
                }
                _ => continue,
            };
            write_control(&mut input, &command).await?;
        }
    }
    .await;
    drop(input);
    drop(events);
    let waited = helper.wait().await;
    if absent {
        lease.confirm_absent();
    }
    waited?;
    result
}

#[cfg(target_os = "linux")]
async fn write_control(
    input: &mut Option<tokio::process::ChildStdin>,
    command: &sandbox_command_supervisor::CommandWire,
) -> anyhow::Result<()> {
    let mut bytes = Vec::new();
    sandbox_command_supervisor::protocol::write_command(&mut bytes, command)?;
    input
        .as_mut()
        .context("closed supervisor input")?
        .write_all(&bytes)
        .await?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
async fn run_process_group(lease: &mut Lease, endpoint: &Path, client: &mut Reader) -> anyhow::Result<(i32, bool)> {
    let mut child = tokio::process::Command::new(self_exe()?)
        .arg("--attach-stdio")
        .arg(endpoint)
        .process_group(0)
        .spawn()?;
    let pid = child.id().context("missing child pid")?;
    lease.started(pid);
    lease.retain_on_failure();
    let mut connected = true;
    // Keep the exited leader waitable until the final signal. Its pid cannot be
    // recycled into an unrelated process group while it is still our child.
    let mut exited = tokio::task::spawn_blocking(move || {
        let leader = Pid::from_raw(pid as i32).context("invalid child pid")?;
        rustix::io::retry_on_intr(|| waitid(WaitId::Pid(leader), WaitIdOptions::EXITED | WaitIdOptions::NOWAIT))?;
        anyhow::Ok(())
    });
    loop {
        tokio::select! {
            result = &mut exited => { result??; break; },
            signal = client_signal(client), if connected => {
                if signal.is_none() { connected = false; }
                crate::host::kill_group(pid,signal.unwrap_or(libc::SIGKILL));
            }
        }
    }
    crate::host::kill_group(pid, libc::SIGKILL);
    let status = child.wait().await?;
    loop {
        // SAFETY: signal zero only checks whether the tracked group still exists.
        if unsafe { libc::killpg(pid as i32, 0) } < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ESRCH) {
                break;
            }
            return Err(err.into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    lease.confirm_absent();
    Ok((exit_code(status), connected))
}

/// The daemon's own executable, for re-running it as each command's root. On Linux this
/// is `/proc/<pid>/exe`, which still opens after the file is deleted or replaced (a build
/// cache pruning the target dir, an upgrade) while the daemon runs.
fn self_exe() -> std::io::Result<std::path::PathBuf> {
    if cfg!(target_os = "linux") {
        Ok(format!("/proc/{}/exe", std::process::id()).into())
    } else {
        std::env::current_exe()
    }
}

#[cfg(test)]
mod tests;
