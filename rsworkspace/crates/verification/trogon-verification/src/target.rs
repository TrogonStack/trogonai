//! Local, single-machine adapter for the Scheduler component.
//! The operator supplies a private directory and already authorized project records.
//! A route selects bytes for a local reader. Existing readers must fence their own work.

mod constants;
mod scheduler;
mod store;

use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result, ensure};
use prost::Message;
use sha2::{Digest, Sha256};

use crate::{
    lifecycle::probe_operation,
    now,
    wire::{
        ApproveRelease, AuthorizeApply, AuthorizeTraffic, HaltDeployment, ReleasePlan, StartDeployment, TargetHistory,
        TargetReceipt,
    },
};
use store::Store;

pub(crate) fn qualify(component: &[u8]) -> Result<()> {
    scheduler::qualify(component)
}

pub(crate) fn suite_digest() -> String {
    scheduler::suite_digest()
}

pub struct LocalTarget {
    store: Store,
}

fn checksum(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn digest(fields: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    hex::encode(hash.finalize())
}

fn latest(history: &TargetHistory, generation: u64) -> Result<&TargetReceipt> {
    let last = history.receipts.last().context("no installed generation")?;
    ensure!(last.generation == generation, "stale or unknown target generation");
    Ok(last)
}

fn prior(history: &TargetHistory) -> Result<(u64, &str)> {
    let Some(last) = history.receipts.last() else {
        return Ok((0, "empty"));
    };
    let baseline = match last.phase.as_str() {
        "routed" => &last.deployment_ref,
        "contained" => &last.evidence_ref,
        _ => anyhow::bail!("previous generation not settled"),
    };
    Ok((last.generation, baseline))
}

fn activation(history: &TargetHistory, generation: u64) -> Result<&TargetReceipt> {
    history
        .receipts
        .iter()
        .rev()
        .find(|r| r.generation == generation && r.phase == "installed")
        .context("no matching activation")
}

fn eligible(history: &TargetHistory, generation: u64) -> Result<&TargetReceipt> {
    let last = latest(history, generation)?;
    ensure!(
        matches!(last.phase.as_str(), "installed" | "probed") && last.passed,
        "generation cannot advance"
    );
    let installed = activation(history, generation)?;
    ensure!(
        installed.suite_digest == scheduler::suite_digest(),
        "conformance suite changed"
    );
    ensure!(installed.expires_at > now()?, "expired release");
    Ok(installed)
}

impl LocalTarget {
    /// An existing target directory must contain an intact journal. Only new directories start empty.
    pub fn open(root: &Path, target_id: &str) -> Result<Self> {
        Ok(Self {
            store: Store::open(root, target_id)?,
        })
    }

    /// Duplicate operations recover their original receipt, even if the current route has changed.
    pub fn receipt(&self, operation: &str) -> Result<Option<TargetReceipt>> {
        self.store
            .read_locked(|history| Ok(history.receipts.iter().find(|r| r.operation == operation).cloned()))
    }

    /// Observe the current phase separately from recovering a historical request.
    /// An installed or routed artifact must still match the bytes checked at installation.
    pub fn readback(&self) -> Result<Option<TargetReceipt>> {
        self.store.read_locked(|history| {
            let Some(last) = history.receipts.last() else {
                return Ok(None);
            };
            if last.phase != "contained" {
                self.store.read_component(&last.artifact_ref)?;
            }
            Ok(Some(last.clone()))
        })
    }

    pub fn install(
        &self,
        start: &StartDeployment,
        plan: &ReleasePlan,
        approval: &ApproveRelease,
        apply: &AuthorizeApply,
        bytes: &[u8],
    ) -> Result<TargetReceipt> {
        ensure!(
            bytes.len() <= 64 * 1024 * 1024 && !bytes.is_empty(),
            "invalid component size"
        );
        let artifact = checksum(bytes);
        let intent = digest(&[
            b"install",
            &start.encode_to_vec(),
            &plan.encode_to_vec(),
            &approval.encode_to_vec(),
            &apply.encode_to_vec(),
            artifact.as_bytes(),
        ]);
        self.store.commit(&apply.operation, &intent, |history| {
            let (generation, baseline) = prior(history)?;
            ensure!(
                plan.target_id == self.store.id
                    && plan.baseline_generation == generation
                    && plan.baseline_ref == baseline
                    && start.baseline_ref == baseline
                    && generation.checked_add(1) == Some(start.generation)
                    && start.generation == apply.generation,
                "wrong target, generation or baseline"
            );
            ensure!(
                !start.release_id.is_empty()
                    && !plan.candidate_ref.is_empty()
                    && !plan.plan_ref.is_empty()
                    && !approval.approval_ref.is_empty()
                    && !approval.packet_ref.is_empty()
                    && plan.candidate_ref == approval.candidate_ref
                    && start.plan_ref == plan.plan_ref
                    && approval.plan_ref == plan.plan_ref
                    && start.approval_ref == approval.approval_ref
                    && apply.authority_ref == approval.approval_ref
                    && approval.artifact_ref == artifact
                    && start.artifact_ref == artifact,
                "installation differs from reviewed packet"
            );
            ensure!(
                approval.expires_at > now()? && approval.expires_at <= plan.deadline,
                "expired or invalid release"
            );
            let slots = plan.probe_slots.iter().map(String::as_str).collect::<BTreeSet<_>>();
            ensure!(
                !slots.is_empty()
                    && slots.len() == plan.probe_slots.len()
                    && slots.iter().all(|s| matches!(*s, "resume" | "reject" | "conformance")),
                "undeclared or unsupported Scheduler probe"
            );
            let installed = self.store.stage(bytes, &artifact)?;
            scheduler::qualify(&installed)?;
            ensure!(approval.expires_at > now()?, "approval expired during installation");
            let suite = scheduler::suite_digest();
            let deployment_ref = digest(&[b"activation", intent.as_bytes(), suite.as_bytes()]);
            Ok(TargetReceipt {
                generation: start.generation,
                phase: "installed".into(),
                artifact_ref: artifact,
                deployment_ref,
                suite_digest: suite,
                passed: true,
                authority_ref: approval.approval_ref.clone(),
                expires_at: approval.expires_at,
                probe_slots: plan.probe_slots.clone(),
                ..Default::default()
            })
        })
    }

    pub fn probe(&self, generation: u64, slot: &str) -> Result<TargetReceipt> {
        let install = self
            .store
            .read_locked(|history| Ok(activation(history, generation)?.clone()))?;
        let op = probe_operation(&install.operation, slot);
        let intent = digest(&[b"probe", install.deployment_ref.as_bytes(), slot.as_bytes()]);
        self.store.commit(&op, &intent, |history| {
            let installed = eligible(history, generation)?;
            ensure!(
                installed.probe_slots.iter().any(|s| s == slot),
                "probe outside approved inventory"
            );
            let component = self.store.read_component(&installed.artifact_ref)?;
            let passed = scheduler::qualify(&component).is_ok();
            ensure!(installed.expires_at > now()?, "approval expired during probe");
            Ok(TargetReceipt {
                phase: "probed".into(),
                passed,
                slot: slot.to_owned(),
                ..installed.clone()
            })
        })
    }

    pub fn route(&self, command: &AuthorizeTraffic) -> Result<TargetReceipt> {
        let intent = digest(&[b"route", &command.encode_to_vec()]);
        self.store.commit(&command.operation, &intent, |history| {
            let installed = eligible(history, command.generation)?;
            ensure!(
                installed.authority_ref == command.authority_ref && installed.deployment_ref == command.deployment_ref,
                "route differs from verified activation"
            );
            let passed = history
                .receipts
                .iter()
                .rev()
                .take_while(|r| r.generation == command.generation)
                .filter(|r| r.phase == "probed" && r.passed)
                .map(|r| &r.slot)
                .collect::<BTreeSet<_>>();
            ensure!(
                installed.probe_slots.iter().all(|slot| passed.contains(slot)),
                "probe inventory incomplete"
            );
            self.store.read_component(&installed.artifact_ref)?;
            ensure!(installed.expires_at > now()?, "approval expired during routing");
            Ok(TargetReceipt {
                phase: "routed".into(),
                ..installed.clone()
            })
        })
    }

    /// Select the exact artifact for a new local dispatch. A pending installation disables routing.
    pub fn routed_bytes(&self) -> Result<Vec<u8>> {
        self.store.read_locked(|history| {
            let route = history.receipts.last().context("target not installed")?;
            ensure!(route.phase == "routed", "target isolated");
            self.store.read_component(&route.artifact_ref)
        })
    }

    /// Fence a generation even when it was halted before a delayed installation reached the adapter.
    pub fn halt(&self, command: &HaltDeployment) -> Result<TargetReceipt> {
        let intent = digest(&[b"halt", &command.encode_to_vec()]);
        self.store.commit(&command.operation, &intent, |history| {
            ensure!(
                !command.reason.trim().is_empty() && !command.cause_ref.trim().is_empty(),
                "missing containment evidence"
            );
            let prior = if let Ok(last) = latest(history, command.generation) {
                ensure!(last.phase != "contained", "already contained");
                last.clone()
            } else {
                let (generation, _) = prior(history)?;
                ensure!(
                    generation.checked_add(1) == Some(command.generation),
                    "stale or skipped halt"
                );
                TargetReceipt {
                    generation: command.generation,
                    ..Default::default()
                }
            };
            Ok(TargetReceipt {
                phase: "contained".into(),
                passed: true,
                slot: String::new(),
                ..prior
            })
        })
    }
}
