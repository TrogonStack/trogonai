#![cfg(feature = "scheduler-target")]

use std::{fs, path::Path, sync::Barrier, thread};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use trogon_verification::{
    now,
    target::LocalTarget,
    wire::{ApproveRelease, AuthorizeApply, AuthorizeTraffic, HaltDeployment, ReleasePlan, StartDeployment},
};

fn halt(generation: u64, operation: &str) -> HaltDeployment {
    HaltDeployment {
        generation,
        operation: operation.into(),
        cause_ref: "observation".into(),
        reason: "drift".into(),
    }
}

#[test]
fn history_failure_cannot_reinitialize_an_existing_target() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path();
    assert!(LocalTarget::open(path, "../elsewhere").is_err());
    assert!(LocalTarget::open(path, ".").is_err());
    let target = LocalTarget::open(path, "scheduler")?;
    let fence = target.halt(&halt(1, "preempt"))?;
    assert_eq!(target.halt(&halt(1, "preempt"))?, fence);
    assert!(target.halt(&halt(2, "preempt")).is_err());
    assert!(target.halt(&halt(3, "skip")).is_err());
    assert!(target.routed_bytes().is_err());
    let history = path.join("scheduler/history.pb");
    let mut bytes = fs::read(&history)?;
    let last = bytes.last_mut().context("expected journal")?;
    *last ^= 1;
    fs::write(&history, &bytes)?;
    assert!(LocalTarget::open(path, "scheduler").is_err());
    fs::rename(&history, path.join("lost-history.pb"))?;
    assert!(LocalTarget::open(path, "scheduler").is_err());
    Ok(())
}

#[test]
fn one_winner_per_generation_survives_reopen() -> Result<()> {
    let root = tempfile::tempdir()?;
    let a = LocalTarget::open(root.path(), "scheduler")?;
    let b = LocalTarget::open(root.path(), "scheduler")?;
    let gate = Barrier::new(2);
    let winners = thread::scope(|scope| {
        let first = scope.spawn(|| {
            gate.wait();
            a.halt(&halt(1, "first"))
        });
        gate.wait();
        let second = b.halt(&halt(1, "second"));
        let first = first.join().map_err(|_| anyhow::anyhow!("first writer exited"))?;
        Ok::<_, anyhow::Error>([first, second].into_iter().flatten().collect::<Vec<_>>())
    })?;
    assert_eq!(winners.len(), 1);
    let winner = winners.first().context("missing winner")?;
    let reopened = LocalTarget::open(root.path(), "scheduler")?;
    assert_eq!(reopened.receipt(&winner.operation)?.as_ref(), Some(winner));
    assert!(reopened.halt(&halt(1, "stale")).is_err());
    Ok(())
}

fn release(bytes: &[u8]) -> Result<(StartDeployment, ReleasePlan, ApproveRelease, AuthorizeApply)> {
    let artifact_ref = hex::encode(Sha256::digest(bytes));
    let start = StartDeployment {
        release_id: "release".into(),
        generation: 1,
        approval_ref: "approved".into(),
        plan_ref: "plan".into(),
        artifact_ref: artifact_ref.clone(),
        baseline_ref: "empty".into(),
    };
    let plan = ReleasePlan {
        change_id: "change".into(),
        candidate_ref: "candidate".into(),
        source_ref: "tree".into(),
        plan_ref: "plan".into(),
        target_id: "scheduler".into(),
        baseline_generation: 0,
        baseline_ref: "empty".into(),
        builder_id: "builder".into(),
        check_items: vec!["codec".into()],
        probe_slots: vec!["conformance".into()],
        deadline: now()? + 600,
    };
    let approval = ApproveRelease {
        candidate_ref: "candidate".into(),
        plan_ref: "plan".into(),
        artifact_ref,
        packet_ref: "packet".into(),
        approval_ref: "approved".into(),
        expires_at: plan.deadline,
        grant_refs: Vec::new(),
    };
    let apply = AuthorizeApply {
        generation: 1,
        authority_ref: "approved".into(),
        operation: "install".into(),
    };
    Ok((start, plan, approval, apply))
}

#[test]
fn unverified_or_fenced_installations_never_become_active() -> Result<()> {
    let root = tempfile::tempdir()?;
    let target = LocalTarget::open(root.path(), "scheduler")?;
    let (start, plan, mut approval, apply) = release(b"invalid")?;
    assert!(
        target
            .install(&start, &plan, &approval, &apply, b"substituted")
            .is_err()
    );
    assert!(target.install(&start, &plan, &approval, &apply, b"invalid").is_err());
    assert!(target.receipt("install")?.is_none());
    approval.expires_at = 1;
    assert!(target.install(&start, &plan, &approval, &apply, b"invalid").is_err());
    approval.expires_at = plan.deadline;
    target.halt(&halt(1, "preempt"))?;
    let delayed = target.install(&start, &plan, &approval, &apply, b"invalid");
    assert!(delayed.is_err_and(|e| e.to_string().contains("baseline")));
    assert!(target.routed_bytes().is_err());
    Ok(())
}

#[test]
fn scheduler_component_is_checked_before_local_route_and_fenced_after_halt() -> Result<()> {
    let artifact = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dist/decider/schedules.wasm");
    let bytes = fs::read(artifact).context("run mise run artifacts:wasm-components before scheduler-target tests")?;
    let root = tempfile::tempdir()?;
    let target = LocalTarget::open(root.path(), "scheduler")?;
    let (start, plan, approval, apply) = release(&bytes)?;
    let activated = target.install(&start, &plan, &approval, &apply, &bytes)?;
    let route = AuthorizeTraffic {
        generation: 1,
        deployment_ref: activated.deployment_ref.clone(),
        authority_ref: approval.approval_ref.clone(),
        operation: "traffic".into(),
    };
    assert!(target.routed_bytes().is_err());
    assert!(target.route(&route).is_err());
    let reopened = LocalTarget::open(root.path(), "scheduler")?;
    assert_eq!(reopened.readback()?.as_ref(), Some(&activated));
    assert_eq!(reopened.install(&start, &plan, &approval, &apply, &bytes)?, activated);
    assert!(reopened.probe(1, "not-approved").is_err());
    let probe = reopened.probe(1, "conformance")?;
    assert!(probe.passed);
    let routed = reopened.route(&route)?;
    assert_eq!(target.routed_bytes()?, bytes);
    let path = root
        .path()
        .join("scheduler")
        .join(format!("{}.wasm", approval.artifact_ref));
    fs::write(path, b"corrupted")?;
    assert!(target.readback().is_err());
    assert!(target.routed_bytes().is_err());
    let contained = target.halt(&halt(1, "contain"))?;
    assert_eq!(target.readback()?, Some(contained));
    assert_eq!(reopened.route(&route)?, routed);
    assert!(reopened.routed_bytes().is_err());
    let mut stale = route;
    stale.operation = "late-route".into();
    assert!(reopened.route(&stale).is_err());
    Ok(())
}
