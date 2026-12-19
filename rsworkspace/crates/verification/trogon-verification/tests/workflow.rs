#![cfg(feature = "scheduler-target")]

use std::{fs, path::Path, process::Command};

use anyhow::{Context as _, Result, bail};
use serde_json::Value;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_verification::{
    Journal, Principal, Service, edge,
    jetstream::JetStreamJournal,
    target::LocalTarget,
    wire::{Command as Request, WithdrawEvidence, command::Action},
    workflow::{Options, run},
};

fn options(root: &Path) -> Options {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..");
    Options {
        root: root.to_owned(),
        component: workspace.join("rsworkspace/dist/decider/schedules.wasm"),
        evidence: workspace.join(".trogonai/verification/evidence"),
        products: None,
        rehearsal: true,
        incident: false,
        reviewer: Some("independent".into()),
        design: String::new(),
        source: String::new(),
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
    opts.source = current(&opts.evidence, "scheduler-proof")?;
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
        assert!(progress.command.is_none());
        assert_eq!(progress.reviewer.as_deref(), Some("independent"));
        let prefix = store.read(project).await?;
        assert_eq!(run(&store, project, &opts).await?.stage, gate);
        assert_eq!(prefix, store.read(project).await?);
        assert_eq!(service.load(project).await?.version("deployment", "scheduler"), 0);
        opts.approve = Some(gate.into());
    }
    let mut changed = opts.clone();
    changed.component = root.path().join("other.wasm");
    fs::write(&changed.component, b"not the reviewed component")?;
    let before = store.read(project).await?;
    assert!(run(&store, project, &changed).await.is_err());
    assert_eq!(before, store.read(project).await?);
    assert_eq!(run(&store, project, &opts).await?.stage, "complete");
    let target = LocalTarget::open(root.path(), "scheduler")?;
    assert_eq!(target.routed_bytes()?, fs::read(&opts.component)?);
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

// Read the original signed scope without exposing the later assignment to the design stage.
fn design_prefix(products: &Path, dir: &Path) -> Result<()> {
    let manifest = "product-receipts.json";
    let mut prefix: Value = serde_json::from_slice(&fs::read(products.join(manifest))?)?;
    let design = ["atlas.json", "issuer.pem", "verification.json", "source.json"];
    for name in design {
        fs::copy(products.join(name), dir.join(name))?;
    }
    prefix["files"]
        .as_object_mut()
        .context("files")?
        .retain(|key, _| design.contains(&key.as_str()));
    prefix["stages"] = serde_json::json!(["design"]);
    prefix["elapsed_ms"]
        .as_object_mut()
        .context("times")?
        .retain(|key, _| key == "design");
    fs::write(dir.join(manifest), serde_json::to_vec(&prefix)?)?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires private scheduler-local product run, Scheduler evidence and Wasm component"]
async fn product_run_requires_separately_submitted_verifier_and_reviewer_commands() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut opts = prepared(root.path())?;
    let project = "scheduler-local";
    opts.rehearsal = false;
    let products = opts.evidence.with_file_name("products").join(project);
    let design = tempfile::tempdir()?;
    #[cfg(unix)]
    fs::set_permissions(design.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    design_prefix(&products, design.path())?;
    opts.products = Some(design.path().to_owned());
    let server = JetStreamTestServer::start().await;
    let store = JetStreamJournal::open(server.client().await, 1).await?;
    let mut writers = tokio::task::JoinSet::new();
    for role in [
        "reviewer",
        "verifier",
        "design-reviewer",
        "code-reviewer",
        "release-owner",
    ] {
        let actor = if role == "verifier" {
            "workflow-verifier"
        } else {
            "independent"
        };
        let service = Service::new(store.clone());
        let connection = server.client().await;
        writers
            .spawn(async move { edge::serve(&connection, &service, Principal { project, actor, role }, role).await });
    }
    let reviewer = server.client().await;
    let verifier = server.client().await;
    for role in [
        "reviewer",
        "verifier",
        "reviewer",
        "reviewer",
        "design-reviewer",
        "reviewer",
        "verifier",
        "reviewer",
        "reviewer",
        "code-reviewer",
        "release-owner",
    ] {
        let progress = run(&store, project, &opts).await?;
        assert_eq!(progress.role.as_deref(), Some(role));
        let actor = if role == "verifier" {
            "workflow-verifier"
        } else {
            "independent"
        };
        assert_eq!(progress.reviewer.as_deref(), Some(actor));
        let command = progress.command.context("missing independent command")?;
        let again = run(&store, project, &opts).await?;
        assert_eq!(again.position, progress.position);
        assert_eq!(again.command.as_ref(), Some(&command));
        let (client, wrong_grant) = if role == "verifier" {
            (&verifier, "reviewer")
        } else {
            (&reviewer, "verifier")
        };
        assert!(edge::request(client, wrong_grant, &command).await.is_err());
        let committed = edge::request(client, role, &command).await?;
        assert!(committed.refusal.is_empty(), "{}", committed.refusal);
        assert_eq!(committed, edge::request(client, role, &command).await?);
        if role == "design-reviewer" {
            let waiting = run(&store, project, &opts).await?;
            assert_eq!(waiting.stage, "implementation");
            assert!(waiting.command.is_none());
            assert_eq!(run(&store, project, &opts).await?.position, waiting.position);
            opts.products = Some(products.clone());
        }
    }
    assert_eq!(run(&store, project, &opts).await?.stage, "complete");
    let target = LocalTarget::open(root.path(), "scheduler")?;
    assert_eq!(target.routed_bytes()?, fs::read(&opts.component)?);
    let service = Service::new(store.clone());
    let state = service.load(project).await?;
    let withdraw = Request {
        project: project.into(),
        id: "withdraw-source".into(),
        kind: "project".into(),
        key: "scope".into(),
        expected_version: state.version("project", "scope"),
        cause: "withdrawn".into(),
        correlation: "scheduler-change".into(),
        action: Some(Action::WithdrawEvidence(WithdrawEvidence {
            target: opts.source.clone(),
            reason: "Withdraw source producer after local routing".into(),
        })),
        pins: vec![],
    };
    let owner = Principal {
        project,
        actor: "owner",
        role: "owner",
    };
    assert!(service.submit(owner, &withdraw).await?.refusal.is_empty());
    assert_eq!(run(&store, project, &opts).await?.stage, "held");
    Ok(())
}
