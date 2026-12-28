use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::fs;
use std::sync::{Barrier, Mutex};
use tempfile::{TempDir, tempdir};
use trogon_workflows::{
    activation::{Approval, ContextRejected, Envelope, Event},
    journal::{Decision, InteractionKind, Journal, QueueDecision, RunState, RunStatus, Start},
    recipe::{self, Recipe, RecipePaths},
    runtime::{Request, Runner},
};

struct Case {
    dir: TempDir,
    recipe: Recipe,
    calls: Mutex<Vec<Request>>,
}

impl Case {
    fn new(source: &str) -> Result<Self> {
        let dir = tempdir()?;
        let file = dir.path().join("main.yaml");
        fs::write(&file, source)?;
        Ok(Self {
            dir,
            recipe: recipe::load(&file)?,
            calls: Mutex::default(),
        })
    }
    fn open(&self) -> Result<Journal> {
        Journal::open(&self.dir.path().join("runs"))
    }
    fn start(&self) -> Result<RunState> {
        self.open()?
            .handle(
                &self.recipe,
                Start::Manual {
                    id: "demo",
                    inputs: json!({}),
                },
                "v1",
                self,
                &Envelope,
            )?
            .context("expected run")
    }
    fn replay(&self, id: &str) -> Result<RunState> {
        self.open()?.rerun(id, &self.recipe, "v1", self)
    }
}

impl Runner for Case {
    fn run(&self, r: &Request) -> Result<String> {
        self.calls.lock().map_err(|_| anyhow::anyhow!("lock"))?.push(r.clone());
        Ok(r.prompt.clone())
    }
}

#[test]
fn durable_approval_preserves_reviewed_output_and_cannot_be_overridden() -> Result<()> {
    let case = Case::new(
        r#"
name: draft
steps:
  - {type: step, id: write, agent: bot, prompt: "Draft"}
  - {type: approval, id: review, prompt: "Publish {{write.output}}?"}
  - {type: step, id: publish, agent: bot, prompt: "Send {{previous.output}}"}
"#,
    )?;
    let state = case.start()?;
    let id = &state.run_id;
    let item = &state.pending[0];
    assert_eq!(
        item.kind,
        InteractionKind::Approval {
            prompt: "Publish Draft?".into()
        }
    );
    assert_eq!(state, case.start()?);
    let journal = case.open()?;
    assert!(journal.decide(id, "/review", "wrong", Decision::Approve).is_err());
    assert!(
        journal
            .decide(id, "/review", &item.revision, Decision::Input("yes".into()))
            .is_err()
    );
    journal.pause(id)?;
    assert_eq!(case.replay(id)?.status, RunStatus::Paused);
    assert!(
        journal
            .decide(id, "/review", &item.revision, Decision::Approve)
            .is_err()
    );
    journal.resume(id)?;
    journal.decide(id, "/review", &item.revision, Decision::Approve)?;
    assert!(journal.decide(id, "/review", &item.revision, Decision::Reject).is_err());
    assert!(journal.rerun(id, &case.recipe, "v2", &case).is_err());
    assert_eq!(case.replay(id)?.output.as_deref(), Some("Send Draft"));
    assert_eq!(case.start()?.status, RunStatus::Completed);
    assert!(journal.pause(id).is_err());
    assert!(journal.completed_event(id).is_err());
    assert_eq!(case.calls.into_inner().map_err(|_| anyhow::anyhow!("lock"))?.len(), 2);
    Ok(())
}

#[test]
fn watch_binds_external_event_to_exact_iteration_and_terminal_payload() -> Result<()> {
    let case = Case::new(
        r#"
name: updates
steps:
  - type: repeat
    id: loop
    maxIterations: 2
    onMaxIterations: abort
    stopWhen: poll.terminal
    steps:
      - {type: watch, id: poll, handler: command, config: {command: "never execute this", pollIntervalSec: 10}}
      - {type: step, id: summarize, agent: bot, prompt: "Seen {{poll.output}}"}
"#,
    )?;
    let state = case.start()?;
    let id = &state.run_id;
    let first = &state.pending[0];
    assert_eq!(first.occurrence, "/loop/1/poll");
    let mut event = Event {
        source: "command".into(),
        id: "one".into(),
        payload: json!({"outcome":"new-activity","payload":"open"}),
        approval: None,
    };
    let journal = case.open()?;
    let signal = |e: &Event| journal.signal(id, &first.occurrence, &first.revision, e);
    assert!(
        signal(&Event {
            source: "other".into(),
            ..event.clone()
        })
        .is_err()
    );
    assert!(
        signal(&Event {
            payload: json!({"outcome":"typo","payload":{}}),
            ..event.clone()
        })
        .is_err()
    );
    signal(&event)?;
    signal(&event)?;
    let second = case.replay(id)?.pending.remove(0);
    assert_eq!(second.occurrence, "/loop/2/poll");
    event.payload = json!({"outcome":"terminal-state","payload":{"state":"closed"}});
    assert!(signal(&event).is_err());
    assert!(
        journal
            .signal(id, &second.occurrence, &second.revision, &event)
            .is_err()
    );
    event.id = "two".into();
    journal.signal(id, &second.occurrence, &second.revision, &event)?;
    assert_eq!(case.replay(id)?.output.as_deref(), Some("Seen {\"state\":\"closed\"}"));
    assert_eq!(case.calls.into_inner().map_err(|_| anyhow::anyhow!("lock"))?.len(), 2);
    Ok(())
}

#[test]
fn interactive_turns_and_repeat_cap_require_distinct_decisions() -> Result<()> {
    let case = Case::new(
        r#"
name: ask
steps:
  - type: repeat
    id: loop
    maxIterations: 1
    onMaxIterations: pause
    steps:
      - {type: step, id: check, agent: bot, prompt: "Question", completion: {containsText: DONE}}
"#,
    )?;
    let state = case.start()?;
    let id = &state.run_id;
    let turn = &state.pending[0];
    assert_eq!(
        turn.kind,
        InteractionKind::Completion {
            output: "Question".into(),
            max_input_bytes: 1_048_576 - "Question\nPrevious response:\nQuestion\nUser input:\n".len(),
        }
    );
    case.open()?
        .decide(id, &turn.occurrence, &turn.revision, Decision::Input("DONE".into()))?;
    let cap = case.replay(id)?.pending.remove(0);
    assert_eq!(cap.kind, InteractionKind::RepeatLimit);
    case.open()?.resume(id)?;
    assert_eq!(case.start()?.pending[0], cap);
    case.open()?
        .decide(id, &cap.occurrence, &cap.revision, Decision::Approve)?;
    assert_eq!(case.replay(id)?.status, RunStatus::Completed);
    let calls = case.calls.into_inner().map_err(|_| anyhow::anyhow!("lock"))?;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].key, "/loop/1/check/turn/2");
    Ok(())
}

#[test]
fn fork_rejection_survives_requeue_and_only_completed_deliveries_expose_event() -> Result<()> {
    let case = Case::new(
        r#"
name: review
on: {source: github}
steps:
  - {type: approval, id: private, prompt: "Publish?"}
"#,
    )?;
    let mut event = Event {
        source: "github".into(),
        id: "fork".into(),
        payload: json!({"id":42}),
        approval: Some(Approval {
            subject: "draft".into(),
            revision: "sha".into(),
        }),
    };
    let journal = case.open()?;
    let QueueDecision::Pending { id, revision } = journal.queue_if_needed(&case.recipe, &event, "v1")? else {
        anyhow::bail!("missing gate")
    };
    assert_eq!(journal.inspect(&id)?.pending[0].occurrence, "/");
    assert!(journal.decide(&id, "/", "stale", Decision::Reject).is_err());
    journal.decide(&id, "/", &revision, Decision::Reject)?;
    assert!(journal.approvals()?.is_empty());
    assert!(matches!(
        case.open()?.queue_if_needed(&case.recipe, &event, "v1")?,
        QueueDecision::Ignore
    ));
    assert!(journal.pending(&id, &case.recipe, "v1").is_err());
    let approved = |event: &Event| {
        journal.handle(
            &case.recipe,
            Start::Delivery {
                event,
                approved_revision: Some("sha"),
            },
            "v1",
            &case,
            &Envelope,
        )
    };
    assert!(approved(&event).is_err());
    assert!(journal.completed_event(&id).is_err());
    event.id = "another".into();
    let state = approved(&event)?.context("missing run")?;
    let gate = &state.pending[0];
    assert!(journal.completed_event(&state.run_id).is_err());
    journal.decide(&state.run_id, "/private", &gate.revision, Decision::Reject)?;
    assert_eq!(case.replay(&state.run_id)?.status, RunStatus::Rejected);
    assert!(journal.resume(&state.run_id).is_err());
    event.id = "approved".into();
    let state = approved(&event)?.context("missing run")?;
    journal.decide(&state.run_id, "/private", &state.pending[0].revision, Decision::Approve)?;
    case.replay(&state.run_id)?;
    assert_eq!(journal.completed_event(&state.run_id)?, event);
    Ok(())
}

#[test]
fn first_success_persists_winner_and_fences_uncertain_sibling() -> Result<()> {
    let case = Case::new(
        r#"
name: race
steps:
  - type: parallel
    id: race
    joinPolicy: any
    branches:
      - {type: step, id: uncertain, agent: bot, prompt: A}
      - {type: step, id: winner, agent: bot, prompt: B}
  - {type: approval, id: gate, prompt: "{{race.output}}"}
"#,
    )?;
    struct Race(Barrier);
    impl Runner for Race {
        fn run(&self, r: &Request) -> Result<String> {
            self.0.wait();
            ensure!(r.prompt == "B", "unknown outcome");
            Ok("winner".into())
        }
    }
    let journal = case.open()?;
    let error = journal
        .handle(
            &case.recipe,
            Start::Manual {
                id: "demo",
                inputs: json!({}),
            },
            "v1",
            &Race(Barrier::new(2)),
            &Envelope,
        )
        .err()
        .context("uncertain losing dispatch must block progress")?;
    let message = error.to_string();
    let id = message.split_whitespace().nth(1).context("run")?;
    assert!(case.replay(id).is_err());
    journal.reconcile(id, "/race/uncertain", "later success")?;
    let state = case.replay(id)?;
    assert_eq!(
        state.pending[0].kind,
        InteractionKind::Approval {
            prompt: "winner".into()
        }
    );
    assert_eq!(case.start()?, state);
    assert!(case.calls.into_inner().map_err(|_| anyhow::anyhow!("lock"))?.is_empty());
    Ok(())
}

#[test]
fn bundled_include_resolves_nested_reuse_only_from_trusted_roots() -> Result<()> {
    let project = tempdir()?;
    let bundle = tempdir()?;
    let shared = tempdir()?;
    let file = project.path().join("base.yaml");
    fs::write(
        &file,
        "name: base\nsteps: [{type: include, id: use, path: 'bundled://review'}]",
    )?;
    fs::write(
        bundle.path().join("review.workflow.json"),
        r#"{"name":"review","steps":[{"type":"include","id":"policy","path":"policy.workflow.yml"}]}"#,
    )?;
    fs::write(bundle.path().join("review.workflow.yaml"), "invalid")?;
    fs::write(
        shared.path().join("policy.workflow.yml"),
        "name: policy\nsteps: [{type: approval, id: gate, prompt: OK}]",
    )?;
    let paths = RecipePaths {
        search: vec![shared.path().to_owned()],
        bundled: Some(bundle.path().to_owned()),
    };
    assert!(recipe::load(&file).is_err());
    paths.load(&file)?;
    for path in [
        "bundled://../review",
        "bundled://missing",
        "review",
        "../policy.workflow.yml",
    ] {
        fs::write(
            &file,
            format!("name: base\nsteps: [{{type: include, id: use, path: '{path}'}}]"),
        )?;
        assert!(paths.load(&file).is_err());
    }
    Ok(())
}

#[test]
fn suspended_parallel_branch_does_not_cancel_its_sibling() -> Result<()> {
    for (join, status) in [("all", RunStatus::Waiting), ("any", RunStatus::Completed)] {
        let case = Case::new(&format!(
            r#"
name: review
steps:
  - type: parallel
    id: parallel
    joinPolicy: {join}
    branches:
      - {{type: approval, id: wait, prompt: "Continue?"}}
      - {{type: step, id: work, agent: bot, prompt: "result"}}
"#
        ))?;
        let state = case.start()?;
        assert_eq!(state.status, status);
        if join == "any" {
            assert!(state.pending.is_empty());
            assert_eq!(state.output.as_deref(), Some("result"));
        } else {
            let gate = &state.pending[0];
            case.open()?
                .decide(&state.run_id, &gate.occurrence, &gate.revision, Decision::Approve)?;
            assert_eq!(case.start()?.status, RunStatus::Completed);
        }
        assert_eq!(case.calls.into_inner().map_err(|_| anyhow::anyhow!("lock"))?.len(), 1);
    }
    Ok(())
}

#[test]
fn invalid_watch_config_and_parallel_interactivity_fail_validation() {
    for node in [
        "{type: watch, id: w, handler: command, config: {command: '{{hidden}}'}}",
        "{type: watch, id: w, handler: github-pr, config: {url: x, prRef: null}}",
        "{type: watch, id: w, handler: github-pr, config: {url: x, pollIntervalSec: 1}}",
        "{type: watch, id: w, handler: unsupported, config: {}}",
        "{type: parallel, id: p, joinPolicy: all, branches: [{type: step, id: s, agent: bot, prompt: Q, completion: {containsText: OK}}]}",
    ] {
        assert!(
            Case::new(&format!("name: invalid\nsteps:\n  - {node}")).is_err(),
            "{node}"
        );
    }
}

#[test]
fn permanent_input_failure_settles_the_run_before_terminating_redelivery() -> Result<()> {
    let case = Case::new(
        r#"
name: review
inputs: {title: prompt}
on: {source: tracker, inputs: {title: issue.title}}
steps: [{type: step, id: review, agent: bot, prompt: "Review {{title}}"}]
"#,
    )?;
    let mut event = Event {
        source: "tracker".into(),
        id: "invalid".into(),
        payload: json!({"issue": {}}),
        approval: None,
    };
    let deliver = |event: &Event| {
        case.open()?.handle(
            &case.recipe,
            Start::Delivery {
                event,
                approved_revision: None,
            },
            "v1",
            &case,
            &Envelope,
        )
    };
    let journal = case.open()?;
    let db = rusqlite::Connection::open(case.dir.path().join("runs"))?;
    db.execute_batch(
        "CREATE TRIGGER fail_rejection BEFORE INSERT ON rejected
         BEGIN SELECT RAISE(ABORT, 'journal unavailable'); END;",
    )?;
    let failed_write = deliver(&event).err().context("expected journal failure")?;
    assert!(failed_write.is::<rusqlite::Error>());
    assert!(!failed_write.is::<ContextRejected>());
    assert!(matches!(
        journal.queue_if_needed(&case.recipe, &event, "v1")?,
        QueueDecision::Dispatch
    ));
    db.execute_batch("DROP TRIGGER fail_rejection")?;
    drop(journal);

    let error = deliver(&event).err().context("expected invalid input")?;
    assert!(error.is::<ContextRejected>());
    let journal = case.open()?;
    let id: String = db.query_row("SELECT id FROM runs WHERE delivery=?1", [&event.id], |row| row.get(0))?;
    let state = journal.inspect(&id)?;
    assert_eq!(state.status, RunStatus::Rejected);
    assert!(state.pending.is_empty());
    assert!(journal.resume(&id).is_err());
    assert!(matches!(
        journal.queue_if_needed(&case.recipe, &event, "v1")?,
        QueueDecision::Ignore
    ));
    event.payload = json!({"issue": {"title": "changed"}});
    assert!(journal.queue_if_needed(&case.recipe, &event, "v1").is_err());
    assert!(case.calls.lock().map_err(|_| anyhow::anyhow!("lock"))?.is_empty());
    Ok(())
}

#[test]
fn rejected_event_redelivery_is_acknowledgeable_but_conflicting_evidence_fails() -> Result<()> {
    let case = Case::new("name: review\non: {source: tracker}\nsteps: [{type: approval, id: gate, prompt: OK}]")?;
    let mut event = Event {
        source: "tracker".into(),
        id: "item".into(),
        payload: json!({}),
        approval: None,
    };
    let journal = case.open()?;
    let state = journal
        .handle(
            &case.recipe,
            Start::Delivery {
                event: &event,
                approved_revision: None,
            },
            "v1",
            &case,
            &Envelope,
        )?
        .context("missing run")?;
    journal.decide(&state.run_id, "/gate", &state.pending[0].revision, Decision::Reject)?;
    assert!(matches!(
        journal.queue_if_needed(&case.recipe, &event, "v1")?,
        QueueDecision::Ignore
    ));
    event.payload = json!({"changed":true});
    assert!(journal.queue_if_needed(&case.recipe, &event, "v1").is_err());
    Ok(())
}

#[test]
fn guidance_budget_includes_prompt_and_previous_response() -> Result<()> {
    let case = Case::new(
        "name: ask\nsteps: [{type: step, id: check, agent: bot, prompt: Question, completion: {containsText: DONE}}]",
    )?;
    let state = case.start()?;
    let turn = &state.pending[0];
    let journal = case.open()?;
    let decide = |input| journal.decide(&state.run_id, &turn.occurrence, &turn.revision, Decision::Input(input));
    let prefix = "Question\nPrevious response:\nQuestion\nUser input:\n";
    let exact = format!("DONE{}", "a".repeat(1_048_576 - prefix.len() - 4));
    assert!(decide(format!("{exact}x")).is_err());
    assert_eq!(journal.inspect(&state.run_id)?, state);
    decide(exact)?;
    assert_eq!(case.replay(&state.run_id)?.status, RunStatus::Completed);
    Ok(())
}
