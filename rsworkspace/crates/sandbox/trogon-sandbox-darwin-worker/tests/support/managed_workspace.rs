use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_nats::{Client, Request};
use serde_json::{Value, json};
use tokio::process::Command;
use trogon_sandbox_client::{CommandOptions, SandboxClient};
use trogon_sandbox_contract::{LeaseId, LeaseRequest, ProviderKind, TenantId, WorkerId};
use trogon_sandbox_protocol::tenant_kv_key;
use trogon_sandbox_workspace_slots::ReservationId;

#[path = "workspace_stdio.rs"]
mod workspace_stdio;
pub use workspace_stdio::Cli;

pub struct Fixture<'a> {
    pub client: &'a Client,
    pub sdk: &'a SandboxClient,
    pub tenant: &'a TenantId,
    pub worker: &'a WorkerId,
    pub manifest: &'a Value,
    pub config: &'a Path,
    pub nats: &'a str,
    pub bin_dir: &'a Path,
    pub stdio_cli: Option<Cli<'a>>,
}

impl Fixture<'_> {
    pub async fn run(&self) -> Result<()> {
        self.seed_mount_policy().await?;
        let mut server = Command::new(self.bin_dir.join("trogon-sandbox-workspace-slot-service"))
            .kill_on_drop(true)
            .arg("--config")
            .arg(self.config)
            .arg("--worker")
            .arg(self.worker.as_str())
            .arg("--nats-url")
            .arg(self.nats)
            .spawn()
            .context("start workspace slot service")?;
        let id = ReservationId::generate();
        let reserve = json!({ "id": id, "repository": "fixture", "revision": "refs/heads/main" });
        let reservation = tokio::time::timeout(Duration::from_secs(25), async {
            loop {
                match self.request_slot("acquire", &reserve).await {
                    Err(error)
                        if error
                            .downcast_ref::<async_nats::RequestError>()
                            .is_some_and(|source| source.kind() == async_nats::RequestErrorKind::NoResponders) =>
                    {
                        ensure!(
                            server.try_wait()?.is_none(),
                            "workspace slot service exited before subscribing"
                        );
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    response => break response,
                }
            }
        })
        .await??;
        ensure!(reservation["outcome"] == "acquired", "workspace acquisition failed");
        ensure!(
            reservation["reservation"]["id"] == id.to_string(),
            "reservation identity changed"
        );
        ensure!(
            self.request_slot("acquire", &reserve).await? == reservation,
            "acquisition replay changed"
        );
        let path = reservation["reservation"]["path"]
            .as_str()
            .context("missing workspace path")?;
        let startup = self.manifest["startup_seconds"]
            .as_u64()
            .context("missing Darwin startup budget")?;
        let request: LeaseRequest = serde_json::from_value(json!({
            "tenant": self.tenant,
            "provider_pref": ["darwin_vm"],
            "spec": {
                "image": {"kind": "registry", "reference": self.manifest["image"]},
                "workspace": {"host_mount": {"path": path, "readonly": false}},
                "env": {},
                "working_dir": "/workspace",
                "cpu_seconds": 60,
                "memory_mib": 512,
                "network_policy": "deny_all",
                "platform": {"guest": {"os": "darwin", "architecture": "arm64", "execution_mode": "native"}}
            },
            "ttl_seconds": startup + 180,
            "idempotency_key": id
        }))?;
        self.wait_for_placement(&request).await?;
        let grant = self
            .sdk
            .lease(&request, Duration::from_secs(startup + 60))
            .await
            .context("grant managed Darwin workspace lease")?;
        let check = self.check_live(&grant.lease_id, path, id).await;
        self.sdk
            .delete_lease(self.tenant.clone(), &grant.lease_id)
            .await
            .context("delete managed Darwin workspace lease")?;
        check?;

        let release = json!({"id": id});
        ensure!(
            self.request_slot("release", &release).await?["outcome"] == "released",
            "slot release failed"
        );
        ensure!(
            self.request_slot("release", &release).await?["outcome"] == "released",
            "slot release replay failed"
        );
        ensure!(
            !Path::new(path).join("proof-output").exists(),
            "guest result survived slot cleanup"
        );
        ensure!(
            self.request_slot("acquire", &reserve).await?["outcome"] == "rejected",
            "retired identity was reused"
        );
        server.kill().await?;
        Ok(())
    }

    async fn wait_for_placement(&self, request: &LeaseRequest) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let profiles = self.sdk.list_capabilities(Some(ProviderKind::DarwinVm)).await?;
                if profiles.iter().any(|profile| {
                    profile
                        .placement
                        .guest_boot
                        .as_ref()
                        .is_some_and(|profile| profile.accepts(self.tenant, &request.spec))
                }) {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .context("broker did not advertise a worker for the managed workspace")?
    }

    async fn check_live(&self, lease: &LeaseId, path: &str, id: ReservationId) -> Result<()> {
        let release = self.request_slot("release", &json!({"id": id})).await?;
        ensure!(
            release["outcome"] == "rejected" && release["reason"] == "busy",
            "workspace released while the guest was mounted"
        );
        let output = self
            .sdk
            .run_command(
                lease,
                [
                    "/bin/sh",
                    "-ec",
                    "test -s .git/HEAD; /bin/cat fixture.txt; /bin/uname -s > proof-output",
                ]
                .map(str::to_owned)
                .into(),
                CommandOptions {
                    cwd: Some("/workspace".to_owned()),
                    ..Default::default()
                },
            )
            .await
            .context("run command in managed Darwin workspace")?;
        ensure!(
            output.exit_code == 0 && output.stdout == b"managed workspace fixture\n",
            "guest checkout read failed: {output:?}"
        );
        ensure!(
            std::fs::read(Path::new(path).join("proof-output"))? == b"Darwin\n",
            "guest write was not visible on the host"
        );
        if trogon_std::env::ReadEnv::var_os(
            &trogon_std::env::SystemEnv,
            "TROGON_SANDBOX_TEST_MANAGED_WORKSPACE_STDIO",
        )
        .as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            workspace_stdio::run(self.sdk, self.client, lease).await?;
        }
        if let Some(cli) = &self.stdio_cli {
            cli.run(lease).await?;
        }
        Ok(())
    }

    async fn seed_mount_policy(&self) -> Result<()> {
        let shares = self.manifest["shares"]
            .as_array()
            .context("missing Darwin workspace grants")?;
        let paths: Vec<_> = shares
            .iter()
            .filter(|share| share["tenant"] == self.tenant.as_str())
            .map(|share| &share["directory"])
            .collect();
        ensure!(!paths.is_empty(), "missing workspace grants for fixture tenant");
        async_nats::jetstream::new(self.client.clone())
            .get_key_value("sandbox-host-mount-allowlist")
            .await?
            .put(
                tenant_kv_key(self.tenant),
                serde_json::to_vec(&json!({"path_prefixes": paths}))?.into(),
            )
            .await?;
        Ok(())
    }

    async fn request_slot(&self, verb: &str, payload: &Value) -> Result<Value> {
        let subject = format!("sandbox.workspace.slots.{}.{verb}", self.worker);
        let request = Request::new()
            .payload(serde_json::to_vec(payload)?.into())
            .timeout(Some(Duration::from_secs(20)));
        let message = self.client.send_request(subject, request).await?;
        Ok(serde_json::from_slice(&message.payload)?)
    }
}
