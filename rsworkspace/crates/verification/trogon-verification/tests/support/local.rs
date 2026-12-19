use super::{DEMO, JetStreamJournal, L};
use anyhow::{Context as _, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};
use trogon_verification::{now, target::LocalTarget, target_worker};

pub struct Target {
    root: tempfile::TempDir,
    component: PathBuf,
    digest: String,
    deadline: u64,
}

impl Target {
    pub fn new() -> Result<Self> {
        let component = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dist/decider/schedules.wasm");
        let digest = hex::encode(Sha256::digest(fs::read(&component)?));
        Ok(Self {
            component,
            digest,
            root: tempfile::tempdir()?,
            deadline: now()? + 600,
        })
    }

    pub fn bind(&self, mut action: L) -> Result<L> {
        let target = LocalTarget::open(self.root.path(), "scheduler")?;
        match &mut action {
            L::RequestBuild(p) => p.plan.as_mut().context("plan")?.deadline = self.deadline,
            L::RecordBuild(p) => p.artifact_ref.clone_from(&self.digest),
            L::RecordArtifactChecks(p) => p.artifact_ref.clone_from(&self.digest),
            L::ApproveRelease(p) => {
                p.artifact_ref.clone_from(&self.digest);
                p.expires_at = self.deadline;
            }
            L::StartDeployment(p) => p.artifact_ref.clone_from(&self.digest),
            L::RecordActivation(p) => {
                let read = target.readback()?.context("activation")?;
                ensure!(
                    read.phase == "installed" && read.operation == p.operation,
                    "activation mismatch"
                );
                p.artifact_ref = read.artifact_ref;
                p.deployment_ref = read.deployment_ref;
                p.isolation_ref = read.evidence_ref;
            }
            L::RecordProbe(p) => {
                let read = target.receipt(&p.operation)?.context("probe")?;
                p.deployment_ref = read.deployment_ref;
                p.passed = read.passed;
                p.evidence_ref = read.evidence_ref;
            }
            L::AuthorizeTraffic(p) => p.deployment_ref = target.readback()?.context("probed")?.deployment_ref,
            L::CompleteDeployment(p) => {
                let read = target.readback()?.context("no route")?;
                ensure!(
                    read.phase == "routed" && read.operation == p.operation,
                    "route mismatch"
                );
                p.deployment_ref = read.deployment_ref;
                p.routing_ref = read.evidence_ref;
                p.health_ref = hex::encode(Sha256::digest(target.routed_bytes()?));
            }
            _ => {}
        }
        Ok(action)
    }

    pub async fn send(&self, store: &JetStreamJournal, op: &str) -> Result<()> {
        let receipt = target_worker::deliver(store, DEMO, self.root.path(), op, Some(&self.component)).await?;
        let recovered = target_worker::deliver(store, DEMO, self.root.path(), op, None).await?;
        assert_eq!(receipt, recovered);
        Ok(())
    }

    pub fn verify_route(&self) -> Result<()> {
        let target = LocalTarget::open(self.root.path(), "scheduler")?;
        assert_eq!(target.routed_bytes()?, fs::read(&self.component)?);
        Ok(())
    }
}
