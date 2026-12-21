use super::*;
use serde_json::json;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn rule() -> Result<On> {
    Ok(serde_json::from_value(json!({
        "github.pull_request": {
            "repository": "owner/repo",
            "repository_id": 42,
            "actions": ["opened", "ready_for_review"],
            "filters": {"pull_request.draft": false},
            "inputs": {"task": "pull_request.title", "number": "number", "sha": "pull_request.head.sha"}
        }
    }))?)
}

fn delivery() -> Event {
    Event {
        source: "github.pull_request".into(),
        id: "delivery-1".into(),
        payload: json!({
            "repository": {"full_name":"Owner/Repo","id":42},
            "action":"opened",
            "number":12,
            "pull_request":{
                "title":"Review import",
                "draft":false,
                "head":{"repo":{"id":42},"sha":SHA}
            }
        }),
    }
}

#[test]
fn passes_only_explicitly_mapped_inputs_and_preserves_types() -> Result<()> {
    let mut event = delivery();
    let rule = rule()?;
    for action in ["opened", "ready_for_review"] {
        event.payload["action"] = json!(action);
        assert_eq!(
            rule.activate(&event, None)?,
            Some(json!({"task":"Review import","number":12,"sha":SHA}))
        );
    }
    Ok(())
}

#[test]
fn unmatched_events_do_not_activate() -> Result<()> {
    let rule = rule()?;
    let mut wrong_source = delivery();
    wrong_source.source = "github.issues".into();
    assert_eq!(rule.activate(&wrong_source, None)?, None);
    for (pointer, replacement) in [
        ("/repository/full_name", json!("other/repo")),
        ("/repository/id", json!(43)),
        ("/action", json!("closed")),
        ("/pull_request/draft", json!(true)),
        ("/pull_request/draft", json!("false")),
        ("/pull_request/draft", Value::Null),
    ] {
        let mut event = delivery();
        *event.payload.pointer_mut(pointer).context("bad fixture path")? = replacement;
        assert_eq!(rule.activate(&event, None)?, None);
    }
    Ok(())
}

#[test]
fn a_fork_needs_both_an_opt_in_and_the_exact_approved_revision() -> Result<()> {
    let mut event = delivery();
    event.payload["pull_request"]["head"]["repo"] = json!({"id":98,"fork":false});
    event.payload["approved_head"] = json!(SHA);
    let mut rule = rule()?;
    assert_eq!(rule.activate(&event, Some(SHA))?, None);
    rule.pull_request.forks = ForkPolicy::Approval;
    assert!(rule.activate(&event, None).is_err());
    assert!(rule.activate(&event, Some(SHA))?.is_some());
    event.payload["pull_request"]["head"]["sha"] = json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert!(rule.activate(&event, Some(SHA)).is_err());
    Ok(())
}

#[test]
fn malformed_identity_and_missing_inputs_fail_closed() -> Result<()> {
    let rule = rule()?;
    for pointer in [
        "/repository/id",
        "/pull_request/head/repo",
        "/pull_request/head/sha",
        "/pull_request/title",
    ] {
        let mut event = delivery();
        *event.payload.pointer_mut(pointer).context("bad fixture path")? = Value::Null;
        assert!(rule.activate(&event, None).is_err());
    }
    let mut event = delivery();
    event.id.clear();
    assert!(rule.activate(&event, None).is_err());
    Ok(())
}

#[test]
fn rejects_unknown_configuration_and_non_scalar_filters() -> Result<()> {
    let mut value = serde_json::to_value(rule()?)?;
    value["github.pull_request"]["fork"] = json!("approval");
    assert!(serde_json::from_value::<On>(value).is_err());
    let mut rule = rule()?;
    rule.pull_request.filters.insert("pull_request".into(), json!({}));
    assert!(rule.validate().is_err());
    Ok(())
}

#[test]
fn diff_only_comes_from_the_trusted_provider_after_matching_and_approval() -> Result<()> {
    let mut rule = rule()?;
    rule.pull_request.inputs.insert("diff".into(), "git.diff".into());
    rule.pull_request.forks = ForkPolicy::Approval;
    let mut event = delivery();
    event.payload["git"] = json!({"diff":"untrusted"});
    event.payload["pull_request"]["head"]["repo"]["id"] = json!(91);
    let mut calls = 0;
    let mut provider = || {
        calls += 1;
        Ok("verified".to_owned())
    };
    assert!(rule.activate_with_diff(&event, None, &mut provider).is_err());
    let result = rule
        .activate_with_diff(&event, Some(SHA), &mut provider)?
        .context("missing inputs")?;
    assert_eq!(result["diff"], "verified");
    assert_eq!(calls, 1);
    Ok(())
}
