use super::{Engine, GitHubSettings};
use crate::api::{ControlRunRequest, Run, SaveWorkflowRequest, StartRunRequest, Workflow};
use anyhow::Result;
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc};
use tempfile::tempdir;
use trogon_std::env::{ReadEnv, SystemEnv};
use trogon_workflows::activation::Event;

fn worker(root: &Path, tenant: &str, github: Option<GitHubSettings>) -> Result<Engine> {
    let binary = root.join("fixture-agent");
    if !binary.exists() {
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
test "$1" = ask
case " $* " in
 *" --deny=* "*" --json --config=context=false --no-skills "*) ;;
 *) exit 2 ;;
esac
test "$HOME" = "$PWD"
test "$TROGONAI_AGENT_HOME" = "$PWD/.trogonai-agent"
test -z "${GITHUB_TOKEN:-}"
/bin/cat >> calls
printf '{"session_id":"saved-session","final_output":"private draft"}'
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
    }
    Engine::open(
        root,
        tenant,
        serde_json::from_value(json!({"reviewer":{"system":"Review only","model":"wire/model"}}))?,
        binary,
        github,
    )
}

fn save(engine: &Engine, source: &str, revision: &str, enabled: bool) -> Result<Workflow> {
    engine.catalog.save(
        "owner",
        SaveWorkflowRequest {
            name: "review".into(),
            recipe: format!("name: review\n{source}"),
            expected_revision: revision.into(),
            enabled,
            ..Default::default()
        },
    )
}

fn start(engine: &Engine, workflow: &Workflow) -> Result<Run> {
    engine.catalog.start(
        "operator",
        StartRunRequest {
            name: "review".into(),
            revision: workflow.revision.clone(),
            request_id: "request".into(),
            inputs_json: "{}".into(),
            ..Default::default()
        },
    )
}

fn control(engine: &Engine, run: &Run, action: &str) -> Result<Run> {
    engine.control(
        "member",
        ControlRunRequest {
            id: run.id.clone(),
            revision: run.decision_revision.clone(),
            action: action.into(),
            ..Default::default()
        },
    )
}

#[test]
fn pinned_run_survives_replacement_restart_and_stale_decisions() -> Result<()> {
    let root = tempdir()?;
    let engine = worker(root.path(), "alpha", None)?;
    let other = worker(root.path(), "beta", None)?;
    assert!(worker(root.path(), "alpha", None).is_err());
    let source = r#"steps:
  - {type: approval, id: check, prompt: "Review?"}
  - {type: step, id: draft, agent: reviewer, prompt: "original"}
"#;
    let workflow = save(&engine, source, "", true)?;
    assert!(save(&engine, source, "", true).is_err());
    assert!(other.catalog.list()?.is_empty());
    let run = start(&engine, &workflow)?;
    let paused = control(&engine, &run, "pause")?;
    assert!(!engine.tick()?);
    assert!(control(&engine, &run, "resume").is_err());
    control(&engine, &paused, "resume")?;
    let replacement = save(
        &engine,
        &source.replace("original", "changed"),
        &workflow.revision,
        false,
    )?;
    assert!(engine.catalog.delete("admin", "review", &workflow.revision).is_err());
    engine.catalog.delete("admin", "review", &replacement.revision)?;
    assert!(engine.tick()?);
    let pending = engine.catalog.read(&run.id)?;
    assert_eq!(pending.subject, "Review?");
    assert!(other.catalog.read(&run.id).is_err());
    assert!(control(&other, &pending, "approve").is_err());
    control(&engine, &pending, "approve")?;
    assert!(control(&engine, &pending, "reject").is_err());
    drop(engine);
    let engine = worker(root.path(), "alpha", None)?;
    assert!(engine.tick()?);
    let result = start(&engine, &workflow)?;
    assert_eq!(result.status, "completed");
    assert_eq!(result.output, "private draft");
    assert_eq!(result.steps[0].session_id, "saved-session");
    assert_eq!(fs::read_to_string(engine.catalog.home.join("agent/calls"))?, "original");
    assert!(!engine.tick()?);
    Ok(())
}

#[test]
fn event_redelivery_cannot_revive_rejected_run_or_start_new_revision() -> Result<()> {
    let root = tempdir()?;
    let engine = worker(root.path(), "alpha", None)?;
    let source = r#"on: {source: tracker.issue}
steps:
  - {type: approval, id: check, prompt: "Accept?"}
  - {type: step, id: draft, agent: reviewer, prompt: "start"}
"#;
    let workflow = save(&engine, source, "", true)?;
    let event = Event {
        source: "tracker.issue".into(),
        id: "change".into(),
        approval: None,
        payload: json!({}),
    };
    engine.deliver(event.clone())?;
    assert!(engine.tick()?);
    let pending = engine.catalog.history("review")?.remove(0);
    control(&engine, &pending, "reject")?;
    assert!(engine.tick()?);
    assert_eq!(engine.catalog.read(&pending.id)?.status, "rejected");
    save(&engine, source, &workflow.revision, false)?;
    engine.deliver(event.clone())?;
    assert!(
        engine
            .deliver(Event {
                payload: json!({"changed":true}),
                ..event.clone()
            })
            .is_err()
    );
    engine.deliver(Event {
        id: "new".into(),
        ..event
    })?;
    assert!(!engine.tick()?);
    assert_eq!(engine.catalog.history("")?.len(), 1);
    assert!(!engine.catalog.home.join("agent/calls").exists());
    Ok(())
}

#[test]
fn watch_signal_targets_one_pending_occurrence_and_is_idempotent() -> Result<()> {
    let root = tempdir()?;
    let engine = worker(root.path(), "alpha", None)?;
    let workflow = save(
        &engine,
        r#"steps:
  - {type: watch, id: build, handler: command, config: {command: "never executed"}}
"#,
        "",
        false,
    )?;
    let run = start(&engine, &workflow)?;
    engine.tick()?;
    let pending = engine.journal.inspect(&run.id)?.pending.remove(0);
    let event = Event {
        source: "watch.command".into(),
        id: "delivery".into(),
        approval: None,
        payload: json!({"run_id":run.id,"occurrence":pending.occurrence,"revision":pending.revision,"outcome":"terminal-state","payload":"ready"}),
    };
    assert!(
        engine
            .deliver(Event {
                source: "watch.github-pr".into(),
                ..event.clone()
            })
            .is_err()
    );
    engine.deliver(event.clone())?;
    engine.tick()?;
    engine.deliver(event)?;
    assert!(!engine.tick()?);
    let result = engine.catalog.read(&run.id)?;
    assert_eq!(result.status, "completed");
    assert!(result.output.contains("ready"));
    Ok(())
}

#[tokio::test]
async fn fork_consent_precedes_session_and_private_draft_requires_separate_publication() -> Result<()> {
    let root = tempdir()?;
    let github = serde_json::from_value(
        json!({"repository":"example/demo","repository_id":42,"token_file":root.path().join("absent"),"allow_fork_approval":true,"review_workflow":"review"}),
    )?;
    let mut engine = worker(root.path(), "alpha", Some(github))?;
    let live = SystemEnv.var("TROGON_WORKFLOW_TEST_AGENT");
    if let Ok(binary) = &live {
        engine.binary = binary.into();
        configure_loopback(&engine).await?;
    }
    save(
        &engine,
        r#"on: {source: github.pull_request, filters: {action: opened}}
steps:
  - {type: step, id: draft, agent: reviewer, prompt: "review fixture"}
"#,
        "",
        true,
    )?;
    let body = serde_json::to_vec(
        &json!({"repository":{"id":42,"full_name":"example/demo"},"number":9,"action":"opened","pull_request":{"base":{"sha":"a".repeat(40),"repo":{"id":42}},"head":{"sha":"b".repeat(40),"repo":{"id":58}}}}),
    )?;
    let event = engine.connector.decode("fork", &Default::default(), &body)?.unwrap();
    engine.deliver(event.clone())?;
    engine.tick()?;
    let run = engine.catalog.history("")?.remove(0);
    assert_eq!(run.status, "approval");
    assert!(engine.catalog.read(&run.id)?.steps.is_empty());
    control(&engine, &run, "approve")?;
    let engine = Arc::new(engine);
    let copy = engine.clone();
    tokio::task::spawn_blocking(move || copy.tick()).await??;
    let draft = engine.catalog.read(&run.id)?;
    assert_eq!(draft.status, "publication");
    assert_eq!(draft.output, "private draft");
    assert!(!draft.steps[0].session_id.is_empty());
    if live.is_ok() {
        assert_ne!(draft.steps[0].session_id, "saved-session");
    }
    assert!(draft.subject.contains(&"b".repeat(40)));
    assert!(control(&engine, &run, "publish").is_err());
    control(&engine, &draft, "reject")?;
    engine.tick()?;
    engine.deliver(event)?;
    assert_eq!(engine.catalog.read(&run.id)?.status, "rejected");
    assert!(!engine.tick()?);
    Ok(())
}

async fn configure_loopback(engine: &Engine) -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let app=axum::Router::new().route("/v1/chat/completions",axum::routing::post(||async{
        ([("content-type","text/event-stream")],concat!(
            "data: {\"id\":\"wire\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"private draft\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"wire\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"))
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = engine.catalog.home.join("agent/.trogonai-agent");
    fs::create_dir(&home)?;
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
    let settings = home.join("settings.json");
    fs::write(
        &settings,
        serde_json::to_vec(
            &json!({"provider":"wire","models":{"wire":"wire/model"},"session_titles":false,"providers":{"wire":{"protocol":"openai-chat-completions","base_url":url,"auth":{"type":"none"},"tool_choice_mode":"send"}}}),
        )?,
    )?;
    fs::set_permissions(settings, fs::Permissions::from_mode(0o600))?;
    Ok(())
}
