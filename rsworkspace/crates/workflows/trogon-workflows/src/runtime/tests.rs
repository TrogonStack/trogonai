use crate::recipe::Step;
use std::collections::BTreeMap;
use std::sync::{Barrier, Mutex};

use serde_json::json;

use super::*;

struct Fixture<F>(F);

impl<F: Fn(&Request) -> Result<String> + Sync> Runner for Fixture<F> {
    fn run(&self, request: &Request) -> Result<String> {
        (self.0)(request)
    }
}

fn step(id: &str, prompt: &str) -> Node {
    Node::Step(Step {
        id: id.into(),
        agent: "reviewer".into(),
        model_id: Some("example".into()),
        effort_level: Some("high".into()),
        prompt: prompt.into(),
        capture_output: true,
        completion: None,
        artifacts: BTreeMap::new(),
    })
}

fn recipe(nodes: Vec<Node>) -> Recipe {
    Recipe {
        name: "review".into(),
        inputs: BTreeMap::new(),
        on: None,
        nodes,
    }
}

#[test]
fn prompt_data_is_inserted_once_and_step_options_reach_runner() -> Result<()> {
    let mut first = step("plan", "Read {{task}}");
    if let Node::Step(step) = &mut first {
        step.artifacts.insert("file".into(), "file.md".into());
    }
    let mut workflow = recipe(vec![
        first,
        step(
            "code",
            "{{previous.output}} / {{steps.plan.output}} / {{artifacts.file}}",
        ),
    ]);
    workflow.inputs.insert("task".into(), "prompt".into());
    let runner = Fixture(|request: &Request| {
        assert_eq!(request.model.as_deref(), Some("example"));
        assert_eq!(request.effort.as_deref(), Some("high"));
        assert_eq!(request.agent, "reviewer");
        Ok(request.prompt.clone())
    });
    let result = execute(&workflow, &json!({"task":"{{task}}"}), &runner)?;
    assert_eq!(result, "Read {{task}} / Read {{task}} / file.md");
    Ok(())
}

#[test]
fn repeat_stops_on_matching_result_and_preserves_occurrences() -> Result<()> {
    let workflow = recipe(vec![
        Node::Repeat {
            id: "loop".into(),
            steps: vec![step("review", "Review")],
            max_iterations: 4,
            on_max_iterations: OnMaxIterations::Abort,
            stop_when: Some("{{review.output}} contains done".into()),
        },
        step("finish", "Status {{review.output}}"),
    ]);
    let calls = Mutex::new(Vec::new());
    let runner = Fixture(|request: &Request| {
        calls.lock().map_err(|_| anyhow!("lock"))?.push(request.key.clone());
        Ok(match request.key.as_str() {
            "/loop/2/review" => "done".into(),
            _ => request.prompt.clone(),
        })
    });
    assert_eq!(execute(&workflow, &json!({}), &runner)?, "Status done");
    assert_eq!(
        calls.into_inner().map_err(|_| anyhow!("lock"))?,
        ["/loop/1/review", "/loop/2/review", "/finish"]
    );
    Ok(())
}

fn parallel_node(policy: JoinPolicy, branches: Vec<Node>) -> Node {
    Node::Parallel {
        id: "join".into(),
        branches,
        join_policy: policy,
    }
}

#[test]
fn parallel_outputs_merge_by_id_after_both_branches_finish() -> Result<()> {
    let workflow = recipe(vec![
        parallel_node(JoinPolicy::All, vec![step("a", "A"), step("b", "B")]),
        step("combine", "{{b.output}}+{{a.output}}"),
    ]);
    let echo = Fixture(|request: &Request| Ok(request.prompt.clone()));
    assert_eq!(execute(&workflow, &json!({}), &echo)?, "B+A");
    Ok(())
}

#[test]
fn parallel_reports_the_failing_step_before_an_earlier_siblings_cancellation() -> Result<()> {
    let branches = [
        Node::Sequence {
            id: "early".into(),
            steps: vec![step("started", "start"), step("skipped", "skip")],
        },
        step("later", "fail"),
    ];
    let started = Barrier::new(2);
    let cancelled = AtomicBool::new(false);
    let runner = Fixture(|request: &Request| {
        ensure!(request.prompt != "skip", "cancelled step ran");
        started.wait();
        cancelled.store(true, Ordering::Release);
        ensure!(request.prompt != "fail", "agent unavailable");
        Ok(String::new())
    });
    let error = parallel(
        &branches,
        &JoinPolicy::All,
        "/join",
        &mut Bindings::default(),
        &runner,
        &[&cancelled],
    )
    .err()
    .context("expected branch failure")?;
    assert_eq!(error.to_string(), "step later failed");
    assert_eq!(error.root_cause().to_string(), "agent unavailable");
    Ok(())
}

#[test]
fn all_settled_drains_branches_and_fails_without_advancing() -> Result<()> {
    let workflow = recipe(vec![
        parallel_node(JoinPolicy::AllSettled, vec![step("a", "A"), step("b", "B")]),
        step("combine", "combine"),
    ]);
    let calls = Mutex::new(Vec::new());
    let runner = Fixture(|request: &Request| {
        calls.lock().map_err(|_| anyhow!("lock"))?.push(request.prompt.clone());
        ensure!(request.prompt != "A", "failed");
        Ok(request.prompt.clone())
    });
    assert!(execute(&workflow, &json!({}), &runner).is_err());
    let mut seen = calls.into_inner().map_err(|_| anyhow!("lock"))?;
    seen.sort();
    assert_eq!(seen, ["A", "B"]);
    Ok(())
}

#[test]
fn invalid_references_and_unbounded_work_are_rejected_before_dispatch() {
    let calls = AtomicBool::new(false);
    let runner = Fixture(|_: &Request| {
        calls.store(true, Ordering::Release);
        Ok("result".into())
    });
    for invalid in [
        step("bad", "{{future.output}}"),
        parallel_node(JoinPolicy::All, vec![step("a", "a"), step("b", "{{a.output}}")]),
        Node::Sequence {
            id: "nest".into(),
            steps: vec![step("bad", "{{previous.output}}")],
        },
        Node::Repeat {
            id: "loop".into(),
            steps: vec![step("review", "Review")],
            max_iterations: 256,
            on_max_iterations: OnMaxIterations::Continue,
            stop_when: None,
        },
    ] {
        let workflow = recipe(vec![step("first", "go"), invalid]);
        assert!(execute(&workflow, &json!({}), &runner).is_err());
    }
    assert!(!calls.load(Ordering::Acquire));
}

#[test]
fn repeat_limit_controls_whether_later_steps_run() -> Result<()> {
    let runner = Fixture(|request: &Request| Ok(request.prompt.clone()));
    let workflow = |on_max_iterations| {
        recipe(vec![
            Node::Repeat {
                id: "loop".into(),
                steps: vec![step("check", "no")],
                max_iterations: 2,
                on_max_iterations,
                stop_when: Some("{{previous.output}} contains yes".into()),
            },
            step("after", "done"),
        ])
    };
    assert!(execute(&workflow(OnMaxIterations::Abort), &json!({}), &runner).is_err());
    assert_eq!(
        execute(&workflow(OnMaxIterations::Continue), &json!({}), &runner)?,
        "done"
    );
    Ok(())
}

#[test]
fn uncaptured_outputs_are_unavailable_to_following_steps() {
    let mut hidden = step("first", "hidden");
    if let Node::Step(step) = &mut hidden {
        step.capture_output = false;
    }
    for reference in ["{{first.output}}", "{{previous.output}}"] {
        assert!(validate(&recipe(vec![hidden.clone(), step("next", reference)])).is_err());
    }
}
