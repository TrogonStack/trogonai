#![cfg(feature = "scheduler-target")]

use std::{fs, path::Path, process::Command};

use anyhow::{Context as _, Result, bail};
use serde_json::Value;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_verification::{
    Journal, Service,
    jetstream::JetStreamJournal,
    target::LocalTarget,
    workflow::{Options, run},
};

fn options(root: &Path) -> Options {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..");
    Options {
        root: root.to_owned(),
        component: Some(workspace.join("rsworkspace/dist/decider/schedules.wasm")),
        release_dir: None,
        checkout: None,
        evidence: workspace.join(".trogonai/verification/evidence"),
        products: None,
        rehearsal: true,
        incident: false,
        reviewer: Some("independent".into()),
        design: String::new(),
        source: Some(String::new()),
        approve: None,
    }
}

#[tokio::test]
async fn bad_inputs_and_rehearsal_authority_cannot_create_live_history() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let store = JetStreamJournal::open(server.client().await, 1).await?;
    let root = tempfile::tempdir()?;
    let mut opts = options(root.path());
    opts.evidence = root.path().into();
    opts.approve = Some("design-admission".into());
    assert!(run(&store, "scheduler", &opts).await.is_err());
    opts.rehearsal = false;
    opts.products = Some(root.path().into());
    assert!(run(&store, "scheduler", &opts).await.is_err());
    opts.approve = None;
    opts.incident = true;
    assert!(run(&store, "scheduler", &opts).await.is_err());
    opts.rehearsal = true;
    opts.incident = false;
    opts.design = "../untrusted".into();
    assert!(run(&store, "rehearsal-scheduler", &opts).await.is_err());
    opts.reviewer = Some("rehearsal-contributor".into());
    assert!(run(&store, "rehearsal-scheduler", &opts).await.is_err());
    for project in ["scheduler", "rehearsal-scheduler"] {
        assert!(store.read(project).await?.is_empty());
    }
    Ok(())
}

fn current(dir: &Path, name: &str) -> Result<String> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if !path.symlink_metadata()?.is_file() || path.metadata()?.len() > 8 << 20 {
            continue;
        }
        let Ok(data) = serde_json::from_slice::<Value>(&fs::read(&path)?) else {
            continue;
        };
        if data.get("producer").and_then(Value::as_str) != Some(name) {
            continue;
        }
        let key = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("invalid object name")?;
        let output = Command::new("python3")
            .arg("-B")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../projects/verification-platform/evidence.py"))
            .arg("--store")
            .arg(dir)
            .args(["inspect", key])
            .output()?;
        if output.status.success()
            && serde_json::from_slice::<Value>(&output.stdout)?["changed"] == serde_json::json!([])
        {
            return Ok(key.into());
        }
    }
    bail!("collect fresh {name} evidence first")
}

fn prepared(root: &Path) -> Result<Options> {
    let mut opts = options(root);
    opts.design = current(&opts.evidence, "scheduler-journal")?;
    opts.source = Some(current(&opts.evidence, "scheduler-proof")?);
    Ok(opts)
}

#[tokio::test]
#[ignore = "requires private Scheduler evidence and the Scheduler Wasm component"]
async fn rehearsal_replays_each_gate_and_contains_incidents() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut opts = prepared(root.path())?;
    let server = JetStreamTestServer::start().await;
    let store = JetStreamJournal::open(server.client().await, 1).await?;
    let service = Service::new(store.clone());
    let project = "rehearsal-scheduler";
    opts.approve = Some("release-review".into());
    for gate in [
        "design-admission",
        "design-review",
        "source-admission",
        "source-review",
        "release-review",
    ] {
        let progress = run(&store, project, &opts).await?;
        assert_eq!(progress.stage, gate);
        assert!(progress.review.is_none());
        assert_eq!(progress.reviewer.as_deref(), Some("independent"));
        let prefix = store.read(project).await?;
        assert_eq!(run(&store, project, &opts).await?.stage, gate);
        assert_eq!(prefix, store.read(project).await?);
        assert_eq!(service.load(project).await?.version("deployment", "scheduler"), 0);
        opts.approve = Some(gate.into());
    }
    let mut changed = opts.clone();
    changed.component = Some(root.path().join("other.wasm"));
    fs::write(
        changed.component.as_ref().context("component")?,
        b"not the reviewed component",
    )?;
    let before = store.read(project).await?;
    assert!(run(&store, project, &changed).await.is_err());
    assert_eq!(before, store.read(project).await?);
    assert_eq!(run(&store, project, &opts).await?.stage, "complete");
    let target = LocalTarget::open(root.path(), "scheduler")?;
    assert_eq!(
        target.routed_bytes()?,
        fs::read(opts.component.as_ref().context("component")?)?
    );
    let state = service.load(project).await?;
    assert!(state.deliveries.values().all(|d| d.accepted()));
    let manifest = state.proofs.manifest("source-proof").context("source claim")?;
    assert!(state.published("source-proof", manifest));
    assert_eq!(run(&store, project, &opts).await?.position, state.position);
    opts.incident = true;
    let incident = run(&store, project, &opts).await?;
    assert_eq!(incident.stage, "incident");
    assert!(target.routed_bytes().is_err());
    assert_eq!(target.readback()?.context("target")?.phase, "contained");
    let held = service.load(project).await?;
    assert!(!held.published("source-proof", manifest));
    assert!(held.lifecycle.claim_held("source-proof"));
    assert_eq!(run(&store, project, &opts).await?.position, incident.position);
    Ok(())
}
