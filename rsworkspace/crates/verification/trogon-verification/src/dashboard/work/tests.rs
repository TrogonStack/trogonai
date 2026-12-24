use super::*;
use serde_json::json;
use trogon_verification::wire::{Fact, ObjectPin, RegisterProject};

fn input() -> serde_json::Value {
    json!({
        "project": format!("repo-test-{}", "a".repeat(40)),
        "report": "b".repeat(64),
        "manifest": "c".repeat(64),
        "requirements": 2, "questions": 0, "proposals": 4
    })
}

#[test]
fn accepts_only_public_counts_and_canonical_identities() -> anyhow::Result<()> {
    let work = parse(&input().to_string()).map_err(anyhow::Error::msg)?;
    assert_eq!(serde_json::to_value(work)?, input());
    for (field, value) in [
        ("project", json!("repo-test")),
        ("project", json!(format!("signed-test-{}", "a".repeat(40)))),
        ("project", json!(format!("bad_name-{}", "a".repeat(40)))),
        ("project", json!(format!("repo-{}", "D".repeat(40)))),
        ("report", json!("a".repeat(63))),
        ("manifest", json!("F".repeat(64))),
        ("questions", json!(-1)),
        ("requirements", json!(true)),
        ("proposals", json!(4294967296_u64)),
        ("text", json!("question")),
    ] {
        let mut candidate = input();
        candidate[field] = value;
        assert!(parse(&candidate.to_string()).is_err());
    }
    let mut missing = input();
    missing
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("expected object"))?
        .remove("manifest");
    assert!(parse(&missing.to_string()).is_err());
    Ok(())
}

#[test]
fn counts_follow_only_the_registered_report_and_current_claims() -> anyhow::Result<()> {
    let work = parse(&input().to_string()).map_err(anyhow::Error::msg)?;
    let mut row = Decision {
        id: "repo-register".into(),
        project: work.project.clone(),
        outcome: Some(Outcome::Accepted(Box::new(Fact {
            value: Some(Value::ProjectRegistered(RegisterProject {
                name: work.project.clone(),
                source_scope: "a".repeat(40),
                policy: "policy".into(),
            })),
        }))),
        pins: vec![ObjectPin {
            digest: work.report.clone(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let registered = registration_report(&row);
    let report = registered.as_deref();
    let mut claims = BTreeMap::new();
    assert!(!work.matches(&row.project, report, &claims));
    let claim = |manifest: &str| ProposeClaim {
        manifest: manifest.into(),
        ..Default::default()
    };
    claims.insert("removal".into(), claim(&work.report));
    assert!(work.matches(&row.project, report, &claims));
    assert!(!work.matches("other", report, &claims));
    assert!(!work.matches(&row.project, None, &claims));
    assert!(!work.matches(&row.project, Some(&work.manifest), &claims));
    claims.insert("journal".into(), claim(&work.manifest));
    assert!(!work.matches(&row.project, report, &claims));
    row.id = "wf-register".into();
    assert!(registration_report(&row).is_none());
    row.id = "repo-register".into();
    row.pins.push(ObjectPin::default());
    assert!(registration_report(&row).is_none());
    Ok(())
}
