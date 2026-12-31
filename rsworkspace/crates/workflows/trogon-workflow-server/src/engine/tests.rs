mod gateway;
mod schedules;

use super::{Engine, GitHubSettings};
use crate::api::{ControlRunRequest, Run, SaveWorkflowRequest, StartRunRequest, Workflow};
use anyhow::Result;
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc};
use tempfile::tempdir;
use trogon_std::env::{ReadEnv, SystemEnv};
use trogon_workflows::activation::{Approval, Event};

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

fn deliver_missing_title(engine: &Engine, mapping: &str, approval: bool) -> Result<Event> {
    let recipe = r#"inputs: {title: prompt}
on: {source: tracker.issue, MAPPING: {title: issue.title}}
steps:
  - {type: step, id: draft, agent: reviewer, prompt: "Review {{title}}"}
"#;
    save(engine, &recipe.replace("MAPPING", mapping), "", true)?;
    let event = Event {
        source: "tracker.issue".into(),
        id: "missing-title".into(),
        approval: approval.then(|| Approval {
            revision: "v1".into(),
            subject: "Review issue".into(),
        }),
        payload: json!({"issue": {}}),
    };
    engine.deliver(event.clone())?;
    Ok(event)
}

#[test]
fn rejected_inputs_stay_terminal_across_approval_and_restart() -> Result<()> {
    for (approval, restart) in [(false, false), (true, false), (false, true), (true, true)] {
        let root = tempdir()?;
        let mut engine = worker(root.path(), "alpha", None)?;
        let event = deliver_missing_title(&engine, "inputs", approval)?;
        let id = engine.catalog.history("review")?.remove(0).id;
        if approval {
            assert!(engine.tick()?);
            let gate = engine.catalog.read(&id)?;
            assert_eq!(gate.status, "approval");
            control(&engine, &gate, "approve")?;
        }
        if restart {
            // Lose the catalog write after the journal has rejected the delivery.
            engine.catalog.lock()?.execute_batch(
                "CREATE TEMP TRIGGER fail_projection BEFORE UPDATE ON jobs
                 WHEN NEW.status IN ('rejected','failed')
                 BEGIN SELECT RAISE(ABORT,'projection unavailable'); END;",
            )?;
            assert!(engine.tick().is_err());
            assert_eq!(engine.journal.inspect(&id)?.status, super::RunStatus::Rejected);
            drop(engine);
            engine = worker(root.path(), "alpha", None)?;
        }
        assert!(engine.tick()?);
        let run = engine.catalog.read(&id)?;
        assert_eq!(run.status, "rejected");
        assert!(run.steps.is_empty());
        assert!(control(&engine, &run, "resume").is_err());
        engine.deliver(event)?;
        assert!(!engine.tick()?);
    }
    Ok(())
}

#[test]
fn unresolved_delivery_context_can_still_be_retried() -> Result<()> {
    let root = tempdir()?;
    let engine = worker(root.path(), "alpha", None)?;
    // The envelope connector cannot resolve external context.
    deliver_missing_title(&engine, "context", false)?;
    assert!(engine.tick()?);
    let run = engine.catalog.history("review")?.remove(0);
    assert_eq!(run.status, "failed");
    assert_eq!(control(&engine, &run, "resume")?.status, "queued");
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
            .unwrap_err()
            .is::<trogon_workflows::activation::ContextRejected>()
    );
    engine.deliver(event.clone())?;
    engine.tick()?;
    engine.deliver(event.clone())?;
    let stale = engine
        .deliver(Event {
            id: "late-delivery".into(),
            ..event
        })
        .unwrap_err();
    assert!(stale.is::<trogon_workflows::activation::ContextRejected>());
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
    if let Ok(binary) = SystemEnv.var("TROGON_WORKFLOW_TEST_GATEWAY") {
        gateway::deliver(&binary, &engine, &body).await?;
    } else {
        engine.deliver(event.clone())?;
    }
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
    // The fixture has no token file, so preflight fails before any network call.
    control(&engine, &draft, "publish")?;
    let copy = engine.clone();
    tokio::task::spawn_blocking(move || copy.tick()).await??;
    let blocked = engine.catalog.read(&run.id)?;
    assert_eq!(blocked.status, "publication");
    assert_eq!(blocked.subject, draft.subject);
    assert!(blocked.error.contains("No review was sent"));
    assert!(control(&engine, &draft, "publish").is_err());
    assert!(control(&engine, &blocked, "resume").is_err());
    control(&engine, &blocked, "reject")?;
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

#[tokio::test]
async fn registered_command_keeps_idle_cursor_across_restart_and_never_runs_recipe_text() -> Result<()> {
    let root = tempdir()?;
    let program = root.path().join("watcher");
    fs::write(
        &program,
        r#"#!/bin/sh
set -eu
data=$(/bin/cat)
case "$data" in
  *'"command":'*) exit 1 ;;
  *'"cursor":null'*) printf '{"outcome":"idle","cursor":"previous"}' ;;
  *'"cursor":"previous"'*) printf '{"outcome":"terminal-state","cursor":"done","payload":"settled"}' ;;
  *) exit 1 ;;
esac
"#,
    )?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
    let open = || {
        worker(root.path(), "alpha", None)?.with_commands(super::Commands::from([(
            "observe".into(),
            vec![program.display().to_string()],
        )]))
    };
    let engine = open()?;
    let workflow = save(
        &engine,
        r#"steps:
  - {type: watch, id: poll, handler: command, config: {command: observe, pollIntervalSec: 10}}
"#,
        "",
        false,
    )?;
    let run = start(&engine, &workflow)?;
    assert!(engine.tick()?);
    assert!(engine.poll_once().await?);
    assert!(!engine.poll_once().await?);
    assert_eq!(engine.catalog.read(&run.id)?.status, "waiting");
    drop(engine);
    let engine = open()?;
    engine.catalog.lock()?.execute("UPDATE polls SET due=unixepoch()", [])?;
    assert!(engine.poll_once().await?);
    assert!(engine.tick()?);
    let result = engine.catalog.read(&run.id)?;
    assert_eq!(result.output, "settled");
    assert_eq!(result.status, "completed");
    assert!(result.steps.is_empty());
    Ok(())
}

#[test]
fn profile_changes_block_already_queued_dispatch() -> Result<()> {
    let root = tempdir()?;
    let engine = worker(root.path(), "alpha", None)?;
    let workflow = save(
        &engine,
        "steps: [{type: step, id: task, agent: reviewer, prompt: Check}]",
        "",
        false,
    )?;
    let run = start(&engine, &workflow)?;
    drop(engine);
    let other = Engine::open(
        root.path(),
        "alpha",
        serde_json::from_value(json!({"reviewer":{"system":"Changed","model":"wire/model"}}))?,
        root.path().join("fixture-agent"),
        None,
    )?;
    assert!(other.tick()?);
    assert_eq!(other.catalog.read(&run.id)?.status, "failed");
    assert!(!other.catalog.home.join("agent/calls").exists());
    Ok(())
}

#[test]
fn signal_queued_before_idle_deadline_cannot_override_timeout_on_dispatch() -> Result<()> {
    let root = tempdir()?;
    let engine = worker(root.path(), "alpha", None)?;
    let workflow = save(
        &engine,
        r#"steps:
  - {type: watch, id: build, handler: command, idleTimeoutSec: 60, config: {command: external}}
"#,
        "",
        false,
    )?;
    let run = start(&engine, &workflow)?;
    engine.tick()?;
    let pending = engine.journal.inspect(&run.id)?.pending.remove(0);
    engine.deliver(Event {
        source: "watch.command".into(),
        id: "delayed".into(),
        approval: None,
        payload: json!({"run_id":run.id,"occurrence":pending.occurrence,"revision":pending.revision,"outcome":"terminal-state","payload":"late"}),
    })?;
    rusqlite::Connection::open(engine.catalog.home.join("runs.sqlite"))?
        .execute("UPDATE interactions SET deadline=unixepoch()-1", [])?;
    engine.tick()?;
    let result = engine.catalog.read(&run.id)?;
    assert_eq!(result.status, "completed");
    assert!(result.output.contains("idle-timeout"));
    assert!(!engine.tick()?);
    Ok(())
}

#[test]
fn manual_retry_compares_input_values() -> Result<()> {
    let root = tempdir()?;
    let engine = worker(root.path(), "alpha", None)?;
    let workflow = save(
        &engine,
        "inputs: {title: prompt, body: prompt}\nsteps: [{type: step, id: task, agent: reviewer, prompt: Check}]",
        "",
        true,
    )?;
    let request = |inputs: &str, revision: &str| {
        engine.catalog.start(
            "owner",
            StartRunRequest {
                name: workflow.name.clone(),
                revision: revision.into(),
                request_id: "same".into(),
                inputs_json: inputs.into(),
                ..Default::default()
            },
        )
    };
    let first = request(r#"{"title":"one","body":"two"}"#, &workflow.revision)?;
    let retry = r#"{"body":"two","title":"one"}"#;
    assert_eq!(request(retry, &workflow.revision)?.id, first.id);
    assert!(request(r#"{"body":"changed","title":"one"}"#, &workflow.revision).is_err());
    assert!(request(retry, "different").is_err());
    assert_eq!(engine.catalog.history("review")?.len(), 1);
    Ok(())
}

#[test]
fn reconciled_receipt_restores_session_without_redispatch() -> Result<()> {
    let root = tempdir()?;
    let engine = worker(root.path(), "alpha", None)?;
    let workflow = save(
        &engine,
        "steps: [{type: step, id: task, agent: reviewer, prompt: Check}]",
        "",
        true,
    )?;
    let run = start(&engine, &workflow)?;
    engine.catalog.lock()?.execute_batch(
        "CREATE TEMP TRIGGER fail_receipt BEFORE UPDATE ON sessions WHEN NEW.status='completed'
         BEGIN SELECT RAISE(ABORT,'simulated ledger failure'); END;",
    )?;
    assert!(engine.tick()?);
    let failed = engine.catalog.read(&run.id)?;
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.steps[0].status, "running");
    let home = engine.catalog.home.clone();
    drop(engine);
    trogon_workflows::journal::Journal::open(&home.join("runs.sqlite"))?.reconcile(
        &run.id,
        "/task",
        "private draft",
    )?;
    let engine = worker(root.path(), "alpha", None)?;
    let path = home.join("runs.sqlite.1.stdout");
    let verified = fs::read(&path)?;
    fs::write(&path, r#"{"session_id":"other","final_output":"mismatch"}"#)?;
    control(&engine, &failed, "resume")?;
    assert!(engine.tick()?);
    let blocked = engine.catalog.read(&run.id)?;
    assert_eq!(blocked.status, "failed");
    assert!(blocked.steps[0].session_id.is_empty());
    fs::write(&path, verified)?;
    control(&engine, &blocked, "resume")?;
    assert!(engine.tick()?);
    let result = engine.catalog.read(&run.id)?;
    assert_eq!(result.status, "completed");
    assert_eq!(result.steps[0].status, "completed");
    assert_eq!(result.steps[0].session_id, "saved-session");
    assert_eq!(result.steps[0].output, "private draft");
    assert_eq!(fs::read_to_string(home.join("agent/calls"))?, "Check");
    Ok(())
}

#[test]
fn oversized_guidance_keeps_managed_decision_open() -> Result<()> {
    let root = tempdir()?;
    let engine = worker(root.path(), "alpha", None)?;
    let workflow = save(
        &engine,
        "steps: [{type: step, id: task, agent: reviewer, prompt: Question, completion: {containsText: DONE}}]",
        "",
        true,
    )?;
    let run = start(&engine, &workflow)?;
    assert!(engine.tick()?);
    let pending = engine.catalog.read(&run.id)?;
    assert_eq!(pending.status, "waiting");
    let respond = |value| {
        engine.control(
            "owner",
            ControlRunRequest {
                id: run.id.clone(),
                revision: pending.decision_revision.clone(),
                action: "respond".into(),
                value,
                ..Default::default()
            },
        )
    };
    assert!(respond("a".repeat(1_048_576)).is_err());
    assert_eq!(respond("short".into())?.status, "queued");
    Ok(())
}

#[test]
fn pause_before_projection_keeps_an_external_watch_resumable() -> Result<()> {
    let root = tempdir()?;
    let engine = worker(root.path(), "alpha", None)?;
    let workflow = save(
        &engine,
        "steps: [{type: watch, id: build, handler: command, config: {command: external}}]",
        "",
        false,
    )?;
    let run = start(&engine, &workflow)?;
    // Split the worker tick at the boundary between journal execution and catalog projection.
    let job = engine.catalog.claim()?.expect("queued job");
    let snapshot = engine
        .journal
        .handle(
            &job.plan,
            super::Start::Manual {
                id: "request",
                inputs: json!({}),
            },
            &job.profile,
            &super::sessions::Sessions {
                engine: &engine,
                run: &run.id,
            },
            engine.connector.as_ref(),
        )?
        .expect("manual run");
    assert_eq!(snapshot.status, super::RunStatus::Waiting);
    let running = engine.catalog.read(&run.id)?;
    control(&engine, &running, "pause")?;
    engine.project(&job, snapshot)?;
    drop(engine);

    let engine = worker(root.path(), "alpha", None)?;
    let paused = engine.catalog.read(&run.id)?;
    assert_eq!(paused.status, "paused");
    assert!(!paused.decision_revision.is_empty());
    control(&engine, &paused, "resume")?;
    assert!(engine.tick()?);
    assert_eq!(engine.catalog.read(&run.id)?.status, "waiting");
    assert_eq!(engine.journal.inspect(&run.id)?.status, super::RunStatus::Waiting);
    Ok(())
}
