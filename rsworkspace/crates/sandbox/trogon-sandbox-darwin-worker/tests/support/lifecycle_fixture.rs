use anyhow::{Context, Result, ensure};
use async_nats::Client;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::ExitStatus,
    time::{Duration, SystemTime},
};
use tokio::process::{Child, Command};
use trogon_sandbox_contract::{LeaseId, ProviderKind, WorkerHeartbeat, WorkerId};
use trogon_std::env::{ReadEnv as _, SystemEnv};

pub struct Lifecycle<'a> {
    pub process: &'a mut Child,
    pub command: &'a mut Command,
    pub state_root: &'a Path,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema: String,
    sequence: u32,
    action: Action,
    lease_id: LeaseId,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Restart,
}

#[derive(Clone, Deserialize, Serialize)]
struct Host {
    pid: u32,
    ppid: u32,
    pgid: u32,
    start: String,
    executable: PathBuf,
    state_directory: PathBuf,
    present: bool,
}

#[derive(Deserialize)]
struct Journal {
    schema: String,
    harness_pid: u32,
    hosts: Vec<Host>,
}

fn custody_root() -> Result<PathBuf> {
    let root = PathBuf::from(
        SystemEnv
            .var_os("TROGON_SANDBOX_TEST_CUSTODY_ROOT")
            .context("missing lifecycle custody root")?,
    );
    ensure!(
        root.is_absolute() && root.canonicalize()? == root,
        "noncanonical custody root"
    );
    Ok(root)
}

fn publish(root: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    let mut pending = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(pending.as_file_mut(), value)?;
    pending.as_file().sync_all()?;
    pending.persist_noclobber(root.join(name))?;
    Ok(())
}

fn journal(root: &Path) -> Result<Option<Journal>> {
    let input = match File::open(root.join("native-host-observations.json")) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let value: Journal = serde_json::from_reader(input)?;
    ensure!(
        value.schema == "native-host-observations-v1" && value.harness_pid == std::process::id(),
        "foreign lifecycle observer"
    );
    Ok(Some(value))
}

async fn heartbeat(client: &Client, worker: &WorkerId, count: u32, since: SystemTime) -> Result<WorkerHeartbeat> {
    let subject = trogon_sandbox_protocol::subjects::worker_heartbeat(ProviderKind::DarwinVm, worker);
    let mut beats = client.subscribe(subject).await?;
    trogon_nats::test_support::confirm_subscribed(client).await?;
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(message) = beats.next().await {
            let beat: WorkerHeartbeat = serde_json::from_slice(&message.payload)?;
            if &beat.worker_id == worker && beat.emitted_at >= since && beat.capacity.current_leases == count {
                return Ok(beat);
            }
        }
        anyhow::bail!("lifecycle worker heartbeat ended")
    })
    .await
    .context("lifecycle heartbeat deadline")?
}

impl Lifecycle<'_> {
    pub fn prepare(&self) -> Result<()> {
        let root = custody_root()?;
        ensure!(
            !root.starts_with(self.state_root),
            "custody must be outside worker state"
        );
        let pid = self.process.id().context("owned worker has already exited")?;
        publish(
            &root,
            "worker-ownership.json",
            &serde_json::json!({
                "schema":"native-worker-ownership-v1", "harness_pid":std::process::id(),
                "worker_pid":pid, "state_root":self.state_root.canonicalize()?
            }),
        )
    }

    async fn restart(&mut self, client: &Client, worker: &WorkerId, request: Request) -> Result<()> {
        let root = custody_root()?;
        let started = SystemTime::now();
        ensure!(
            request.schema == "native-worker-lifecycle-request-v1" && request.sequence == 1,
            "unexpected lifecycle request"
        );
        let Action::Restart = request.action;
        let pid = self.process.id().context("owned worker exited before restart")?;
        let before = heartbeat(client, worker, 1, started).await?;
        let host = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(journal) = journal(&root)? {
                    let hosts: Vec<_> = journal
                        .hosts
                        .into_iter()
                        .filter(|host| {
                            host.present && host.ppid == pid && host.state_directory.starts_with(self.state_root)
                        })
                        .collect();
                    if hosts.len() == 1 {
                        return Ok::<_, anyhow::Error>(hosts[0].clone());
                    }
                    ensure!(hosts.len() <= 1, "restart requires a sole live owned VMhost");
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("no authoritative sole VMhost observation")??;
        publish(
            &root,
            "restart-before-kill.json",
            &serde_json::json!({"harness_pid":std::process::id(), "worker_pid":pid, "lease_id":request.lease_id, "host":host, "heartbeat":before}),
        )?;
        self.process.start_kill()?;
        let old_status = tokio::time::timeout(Duration::from_secs(10), self.process.wait()).await??;
        let retired_at = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(journal) = journal(&root)?
                    && journal.hosts.iter().any(|known| {
                        known.pid == host.pid
                            && known.start == host.start
                            && known.executable == host.executable
                            && !known.present
                    })
                {
                    return Ok::<_, anyhow::Error>(SystemTime::now());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("VMhost did not naturally retire through stdin EOF")??;
        let replacement_started = SystemTime::now();
        *self.process = self.command.spawn().context("replacement worker spawn failed")?;
        publish(
            &root,
            "worker-ownership-2.json",
            &serde_json::json!({
                "schema":"native-worker-ownership-v1", "harness_pid":std::process::id(),
                "worker_pid":self.process.id().context("replacement worker exited")?,
                "state_root":self.state_root.canonicalize()?
            }),
        )?;
        let after = heartbeat(client, worker, 0, replacement_started).await?;
        ensure!(
            self.process.try_wait()?.is_none(),
            "replacement worker exited after heartbeat"
        );
        publish(
            &root,
            "lifecycle-response-1.json",
            &serde_json::json!({
                "schema":"native-worker-lifecycle-response-v1", "sequence":1, "status":"restarted",
                "harness_pid":std::process::id(), "lease_id":request.lease_id,
                "old_worker_pid":pid, "old_worker_exit":old_status.to_string(), "old_host":host,
                "old_host_absent":true, "natural_retirement_millis":retired_at.duration_since(started)?.as_millis(),
                "replacement_worker_pid":self.process.id(), "fresh_worker_current_leases":after.capacity.current_leases,
                "fresh_worker_heartbeat":after
            }),
        )
    }

    pub async fn supervise(mut self, node: &mut Child, client: &Client, worker: &WorkerId) -> Result<ExitStatus> {
        let root = custody_root()?;
        supervise_restarts(&root, node, async |request| self.restart(client, worker, request).await).await
    }
}

async fn supervise_restarts(
    root: &Path,
    node: &mut Child,
    mut restart: impl AsyncFnMut(Request) -> Result<()>,
) -> Result<ExitStatus> {
    let request = root.join("lifecycle-request-1.json");
    let mut consumed = false;
    loop {
        tokio::select! {
            status = node.wait() => {
                let status = status?;
                ensure!(!status.success() || consumed, "lifecycle probe exited before a completed restart");
                return Ok(status);
            },
            () = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
        if !consumed && request.is_file() {
            let request = serde_json::from_reader(File::open(&request)?)?;
            restart(request).await?;
            consumed = true;
        }
    }
}

#[cfg(test)]
#[path = "lifecycle_fixture/tests.rs"]
mod regression_tests;
