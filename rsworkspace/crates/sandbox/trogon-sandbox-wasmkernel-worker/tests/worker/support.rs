//! Starts the worker binary and speaks to it as the broker does.

use std::error::Error;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_nats::Client;
use futures::StreamExt as _;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::{Child, Command};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{
    CancelIntent, LeaseAttemptIdentity, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload,
    ProviderDispatchReply, RunCommandResponse, WorkerHeartbeat,
};
use trogon_sandbox_protocol::{
    AUTH_HEADER, DispatchSigner, ENV_FENCE_FILE, ENV_PUBLIC_KEYS, ENV_PUBLIC_KEYS_FILE, ENV_VERIFY_MODE,
    OP_LEASE_DISPATCH, VerbScope, nats_transfer, subjects,
};

use crate::constants::{KIND, MAX_LEASES, TENANT, WAIT};

pub(crate) type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

/// A NATS server, the folder of a worker, and the key its requests are signed with.
pub(crate) struct Fixture {
    pub(crate) folder: TempDir,
    pub(crate) client: Client,
    pub(crate) signer: DispatchSigner,
    server: JetStreamTestServer,
}

/// A worker process and what it last said of itself.
pub(crate) struct Worker {
    pub(crate) beat: WorkerHeartbeat,
    pub(crate) child: Child,
}

/// A granted lease and the scope its requests are signed for.
#[derive(Clone)]
pub(crate) struct Granted {
    pub(crate) scope: VerbScope,
    pub(crate) identity: LeaseAttemptIdentity,
}

impl Fixture {
    pub(crate) async fn start() -> TestResult<Self> {
        let server = JetStreamTestServer::start().await;
        Ok(Self {
            folder: tempfile::tempdir()?,
            client: server.client().await,
            signer: DispatchSigner::new("wasmkernel-worker-test", [42; 32]),
            server,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        self.folder.path()
    }

    /// Where the worker keeps the folders of its leases.
    pub(crate) fn lease_folders(&self) -> TestResult<Vec<PathBuf>> {
        let folders = self.path().join("state/leases");
        Ok(std::fs::read_dir(folders)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<_, _>>()?)
    }

    pub(crate) fn command(&self, options: Vec<OsString>) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-wasmkernel-worker"));
        command
            .args(options)
            .args(["--nats-url", &format!("nats://{}", self.server.address())])
            .args(["--max-leases", &MAX_LEASES.to_string()])
            .args(["--metrics-addr", "127.0.0.1:0"])
            .arg("--state-dir")
            .arg(self.path().join("state"))
            .env(ENV_VERIFY_MODE, "require")
            .env(
                ENV_PUBLIC_KEYS,
                format!("{}:{}", self.signer.key_id(), self.signer.public_key_b64()),
            )
            .env_remove(ENV_PUBLIC_KEYS_FILE)
            .env(ENV_FENCE_FILE, self.path().join("fence"))
            // A host must not see this.
            .env("WORKER_TOKEN", "worker-secret")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    /// Starts the worker and waits until it announces itself.
    pub(crate) async fn worker(&self, options: Vec<OsString>) -> TestResult<Worker> {
        let mut beats = self.client.subscribe(subjects::worker_heartbeat_filter(KIND)).await?;
        self.client.flush().await?;
        let mut child = self.command(options).spawn()?;
        let beat = tokio::select! {
            beat = tokio::time::timeout(WAIT * 2, beats.next()) => beat?.ok_or("no heartbeat")?,
            status = child.wait() => return Err(format!("the worker ended with {}", status?).into()),
        };
        Ok(Worker {
            beat: serde_json::from_slice(&beat.payload)?,
            child,
        })
    }

    /// The leases the worker counts, from its next heartbeats until `expected` or the time is up.
    pub(crate) async fn wait_for_held(&self, expected: u32) -> TestResult {
        let mut beats = self.client.subscribe(subjects::worker_heartbeat_filter(KIND)).await?;
        let mut last = None;
        let reached = async {
            while let Some(beat) = beats.next().await {
                let beat: WorkerHeartbeat = serde_json::from_slice(&beat.payload)?;
                last = Some(beat.capacity.current_leases);
                if last == Some(expected) {
                    return Ok(());
                }
            }
            Err::<(), Box<dyn Error + Send + Sync>>("no heartbeat".into())
        };
        match tokio::time::timeout(WAIT, reached).await {
            Ok(reached) => reached,
            Err(_) => Err(format!("the worker counts {last:?} leases and not {expected}").into()),
        }
    }

    pub(crate) async fn dispatch(
        &self,
        worker: &Worker,
        lease: &str,
        attempt: &str,
        spec: Value,
    ) -> TestResult<(ProviderDispatchReply, Granted)> {
        let mut dispatch = json!({
            "lease_id": lease,
            "request": {
                "tenant": TENANT,
                "provider_pref": ["wasmkernel"],
                "spec": {
                    "image": {"kind": "registry", "reference": {"registry": "", "repository": "alpine"}},
                    "workspace": {"empty": {}},
                    "cpu_seconds": 10,
                    "memory_mib": 512,
                    "env": {},
                },
                "ttl_seconds": 600,
                "idempotency_key": lease,
            },
            "target": {"worker_id": worker.beat.worker_id, "attempt_id": attempt, "epoch": 1},
        });
        if let (Some(base), Value::Object(spec)) = (dispatch.pointer_mut("/request/spec"), spec) {
            base.as_object_mut().ok_or("no spec")?.extend(spec);
        }
        let dispatch: ProviderDispatchPayload = serde_json::from_value(dispatch)?;
        let target = dispatch.target.clone().ok_or("no target")?;
        let granted = Granted {
            scope: VerbScope {
                tenant: dispatch.request.tenant.clone(),
                lease_id: dispatch.lease_id.clone(),
                worker_id: Some(target.worker_id.clone()),
                attempt_id: Some(target.attempt_id.clone()),
                epoch: target.epoch,
            },
            identity: LeaseAttemptIdentity {
                lease_id: dispatch.lease_id.clone(),
                provider: KIND,
                target: target.clone(),
            },
        };
        let signed = self
            .signer
            .sign_payload(&serde_json::to_vec(&dispatch)?, OP_LEASE_DISPATCH)?;
        let subject = subjects::worker_dispatch(KIND, &target.worker_id);
        let reply = tokio::time::timeout(WAIT, self.client.request(subject, signed.into())).await??;
        Ok((serde_json::from_slice(&reply.payload)?, granted))
    }

    pub(crate) async fn lease(&self, worker: &Worker, lease: &str, spec: Value) -> TestResult<Granted> {
        let (reply, granted) = self.dispatch(worker, lease, &format!("{lease}-attempt"), spec).await?;
        match reply {
            ProviderDispatchReply::Granted(_) => Ok(granted),
            other => Err(format!("not granted: {other:?}").into()),
        }
    }

    /// Sends a request signed for `scope`. An error when nobody answers within `wait`.
    pub(crate) async fn request<T: DeserializeOwned>(
        &self,
        scope: &VerbScope,
        subject: String,
        body: &impl Serialize,
        wait: Duration,
    ) -> TestResult<T> {
        let body = serde_json::to_vec(body)?;
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(AUTH_HEADER, self.signer.sign_verb(&subject, &body, scope)?);
        let reply = nats_transfer::request(&self.client, &subject, body.into(), Some(headers), wait).await?;
        Ok(serde_json::from_slice(&reply)?)
    }

    /// Sends the verb `verb` for a lease. `body` needs no lease id.
    pub(crate) async fn verb<T: DeserializeOwned>(&self, lease: &Granted, verb: &str, body: Value) -> TestResult<T> {
        let (subject, body) = verb_request(lease, verb, body);
        self.request(&lease.scope, subject, &body, WAIT).await
    }

    pub(crate) async fn run(&self, lease: &Granted, command: &[&str]) -> TestResult<RunCommandResponse> {
        self.verb(lease, "run_command", json!({ "command": command })).await
    }

    pub(crate) async fn clean_up(&self, lease: &Granted, intent: CancelIntent) -> TestResult<ProviderCleanupResponse> {
        let request = ProviderCleanupRequest {
            identity: lease.identity.clone(),
            intent,
        };
        let subject = subjects::worker_cleanup(KIND, &lease.identity.target.worker_id);
        self.request(&lease.scope, subject, &request, WAIT).await
    }

    pub(crate) async fn release(&self, lease: &Granted) -> TestResult {
        match self.clean_up(lease, CancelIntent::Release).await? {
            ProviderCleanupResponse::Cleaned { .. } => Ok(()),
            other => Err(format!("not cleaned: {other:?}").into()),
        }
    }
}

pub(crate) fn verb_request(lease: &Granted, verb: &str, mut body: Value) -> (String, Value) {
    let id = lease.scope.lease_id.as_str();
    if let Some(body) = body.as_object_mut() {
        body.insert("lease_id".into(), id.into());
    }
    let subject = format!("sandbox.provider.{}.{verb}.{id}", subjects::provider_token(KIND));
    (subject, body)
}

impl Worker {
    /// The processes this worker started that still run.
    pub(crate) async fn hosts(&self) -> TestResult<Vec<u32>> {
        let parent = self.child.id().ok_or("the worker has ended")?;
        Ok(processes()
            .await?
            .into_iter()
            .filter(|(_, of)| *of == parent)
            .map(|(pid, _)| pid)
            .collect())
    }

    /// Asks the worker to stop as a service manager does.
    pub(crate) async fn terminate(mut self) -> TestResult<std::process::ExitStatus> {
        let pid = self.child.id().ok_or("the worker has ended")?;
        Command::new("kill").args(["-TERM", &pid.to_string()]).status().await?;
        Ok(tokio::time::timeout(WAIT, self.child.wait()).await??)
    }

    /// Kills the worker with no chance to clean up.
    pub(crate) async fn crash(mut self) -> TestResult {
        self.child.start_kill()?;
        self.child.wait().await?;
        Ok(())
    }
}

/// Every running process with its parent. One that has ended but was not reaped does not count: a container may have
/// nobody who reaps what a killed worker leaves.
async fn processes() -> TestResult<Vec<(u32, u32)>> {
    let listed = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,stat="])
        .output()
        .await?;
    Ok(String::from_utf8(listed.stdout)?
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (pid, parent, state) = (fields.next()?, fields.next()?, fields.next()?);
            (!state.starts_with('Z')).then_some(())?;
            Some((pid.parse().ok()?, parent.parse().ok()?))
        })
        .collect())
}

/// Returns once none of `pids` runs.
pub(crate) async fn wait_until_gone(pids: &[u32], within: Duration) -> TestResult {
    let gone = async {
        while processes().await?.iter().any(|(pid, _)| pids.contains(pid)) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        TestResult::Ok(())
    };
    tokio::time::timeout(within, gone)
        .await
        .map_err(|_| "a host outlives its worker")?
}

/// What an answered command left behind: its exit code and stdout as text.
pub(crate) fn completed(response: RunCommandResponse) -> TestResult<(i32, String)> {
    match response {
        RunCommandResponse::Completed(output) => Ok((output.exit_code, String::from_utf8_lossy(&output.stdout).into())),
        other => Err(format!("not completed: {other:?}").into()),
    }
}
