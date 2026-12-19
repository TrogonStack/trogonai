use std::{fs, path::Path};

use serde_json::{Value, json};
use ssh_key::PrivateKey;
use trogon_nats::test_support::JetStreamTestServer;

use super::*;
use crate::{
    review::tests::{approve, signing_key},
    wire::{WithdrawEvidence, command::Action},
};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const PROJECT: &str = "sample-0123456789abcdef0123456789abcdef01234567";

fn report(dir: &Path) -> Result<Options> {
    let evidence = dir.join("evidence");
    fs::create_dir(&evidence)?;
    let mut checks = vec![];
    for (id, method) in [("removal", "lean"), ("reachability", "tlc")] {
        let artifact = format!("recorded result of {id}");
        let hash = digest(artifact.as_bytes());
        fs::write(evidence.join(&hash), artifact)?;
        checks.push(json!({
            "id": id, "method": method, "objective": format!("prove {id}"),
            "inventory": ["statement"], "controls": ["mutation"], "digest": hash
        }));
    }
    let report = dir.join("report.json");
    fs::write(
        &report,
        serde_json::to_vec(&json!({
            "schema": 1, "commit": COMMIT, "tree": "b".repeat(40), "config": "c".repeat(64),
            "checks": checks,
        }))?,
    )?;
    Ok(Options {
        report,
        reviewer: "judge".into(),
        trust: None,
    })
}

fn enroll(args: &mut Options, reviewer: &PrivateKey, verifier: &PrivateKey) -> Result<()> {
    let dir = args.report.parent().context("parent")?;
    for (role, key) in [("reviewer", reviewer), ("verifier", verifier)] {
        fs::write(dir.join(format!("{role}.pub")), key.public_key().to_openssh()?)?;
    }
    args.trust = Some(dir.to_owned());
    Ok(())
}

#[test]
fn rejects_unbound_or_ambiguous_inputs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut args = report(dir.path())?;
    let original: Value = serde_json::from_slice(&fs::read(&args.report)?)?;
    assert!(Inputs::load(PROJECT, &args).is_ok());
    assert!(Inputs::load(&format!("other-{}", "f".repeat(40)), &args).is_err());
    for slug in ["rehearsal", "rehearsal-example", "signed-test", "0", "a_b"] {
        assert!(Inputs::load(&format!("{slug}-{COMMIT}"), &args).is_err());
    }
    for reviewer in ["operator", "-reviewer", "workflow-verifier", "rehearsal-judge"] {
        args.reviewer = reviewer.into();
        assert!(Inputs::load(PROJECT, &args).is_err());
    }
    args.reviewer = "judge".into();
    let key = signing_key()?;
    enroll(&mut args, &key, &key)?;
    assert!(Inputs::load(PROJECT, &args).is_err());
    args.trust = None;
    for field in ["id", "digest"] {
        let mut bad = original.clone();
        bad["checks"][1][field] = original["checks"][0][field].clone();
        fs::write(&args.report, serde_json::to_vec(&bad)?)?;
        assert!(Inputs::load(PROJECT, &args).is_err());
    }
    for (field, value) in [
        ("controls", json!(["statement"])),
        ("controls", json!([])),
        ("inventory", json!(["x", "x"])),
        ("method", json!("unknown")),
        ("accepted", json!(true)),
    ] {
        let mut bad = original.clone();
        bad["checks"][0][field] = value;
        fs::write(&args.report, serde_json::to_vec(&bad)?)?;
        assert!(Inputs::load(PROJECT, &args).is_err());
    }
    Ok(())
}

#[tokio::test]
async fn proposals_are_atomic_at_input_validation_and_never_self_approve() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let store = JetStreamJournal::open(server.client().await, 1).await?;
    let dir = tempfile::tempdir()?;
    let mut args = report(dir.path())?;
    let inputs = Inputs::load(PROJECT, &args)?;
    let path = dir.path().join("evidence").join(&inputs.report.checks[1].digest);
    fs::write(&path, b"changed")?;
    assert!(run(&store, PROJECT, &args).await.is_err());
    assert!(store.read(PROJECT).await?.is_empty());
    fs::write(&path, &inputs.evidence[1])?;
    for _ in 0..2 {
        let status = run(&store, PROJECT, &args).await?;
        assert_eq!(status.stage, "submitted");
        assert_eq!(status.position, 3);
        assert!(status.review.is_none());
    }
    enroll(&mut args, &signing_key()?, &signing_key()?)?;
    assert!(run(&store, PROJECT, &args).await.is_err());
    assert_eq!(store.read(PROJECT).await?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn an_unsigned_review_role_cannot_advance_the_run() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let store = JetStreamJournal::open(server.client().await, 1).await?;
    let dir = tempfile::tempdir()?;
    let mut args = report(dir.path())?;
    enroll(&mut args, &signing_key()?, &signing_key()?)?;
    let status = run(&store, PROJECT, &args).await?;
    let request: Value = serde_json::from_str(&status.review.context("review")?)?;
    let unsigned: Command = serde_json::from_value(request["command"].clone())?;
    let reviewer = Principal {
        project: PROJECT,
        actor: "judge",
        role: "reviewer",
    };
    let receipt = Service::new(store.clone()).submit(reviewer, &unsigned).await?;
    assert!(receipt.refusal.is_empty());
    assert!(run(&store, PROJECT, &args).await.is_err());
    assert_eq!(store.read(PROJECT).await?.len(), 4);
    Ok(())
}

#[tokio::test]
async fn signed_claims_resume_only_on_the_same_journal_and_policy() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let store = JetStreamJournal::open(server.client().await, 1).await?;
    let dir = tempfile::tempdir()?;
    let mut args = report(dir.path())?;
    let reviewer = signing_key()?;
    let verifier = signing_key()?;
    enroll(&mut args, &reviewer, &verifier)?;
    let inputs = Inputs::load(PROJECT, &args)?;
    for check in &inputs.report.checks {
        for (expected, role) in [
            ("admission", "reviewer"),
            ("support", "verifier"),
            ("acceptance", "reviewer"),
            ("publication", "reviewer"),
        ] {
            let status = run(&store, PROJECT, &args).await?;
            assert_eq!(status.stage, expected);
            assert_eq!(status.claim.as_deref(), Some(check.id.as_str()));
            assert_eq!(status.role, Some(role));
            let document = status.review.context("review")?;
            assert_eq!(
                run(&store, PROJECT, &args).await?.review.as_deref(),
                Some(document.as_str())
            );
            let (actor, key) = if role == "reviewer" {
                ("judge", &reviewer)
            } else {
                (VERIFIER, &verifier)
            };
            let principal = Principal {
                project: PROJECT,
                actor,
                role,
            };
            let receipt = approve(&store, principal, key, &document).await?;
            assert!(receipt.refusal.is_empty(), "{}", receipt.refusal);
        }
    }
    let status = run(&store, PROJECT, &args).await?;
    assert_eq!(status.stage, "complete");
    assert_eq!(status.position, 25);
    let journal = store.read(PROJECT).await?;
    let state = Project::replay(PROJECT, &journal)?;
    let manifest = digest(&inputs.bytes);
    assert!(inputs.report.checks.iter().all(|c| state.published(&c.id, &manifest)));
    enroll(&mut args, &signing_key()?, &verifier)?;
    assert!(run(&store, PROJECT, &args).await.is_err());
    enroll(&mut args, &reviewer, &verifier)?;
    assert_eq!(run(&store, PROJECT, &args).await?.stage, "complete");
    assert_eq!(store.read(PROJECT).await?, journal);
    let withdrawal = Command {
        project: PROJECT.into(),
        kind: "project".into(),
        key: "scope".into(),
        id: "withdraw".into(),
        correlation: "repository".into(),
        cause: "invalidated".into(),
        expected_version: 1,
        action: Some(Action::WithdrawEvidence(WithdrawEvidence {
            target: manifest,
            reason: "recheck required".into(),
        })),
        ..Default::default()
    };
    let owner = Principal {
        project: PROJECT,
        actor: "operator",
        role: "owner",
    };
    let receipt = Service::new(store.clone()).submit(owner, &withdrawal).await?;
    assert!(receipt.refusal.is_empty());
    assert!(run(&store, PROJECT, &args).await.is_err());
    Ok(())
}
