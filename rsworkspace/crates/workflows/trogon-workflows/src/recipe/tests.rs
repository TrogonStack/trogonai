use std::fs;

use anyhow::{Result, ensure};
use serde_json::json;
use tempfile::tempdir;

use super::{Node, load};

const LEAF: &str = r#"{"name":"leaf","steps":[{"type":"step","id":"draft","agent":"writer","prompt":"draft"}]}"#;

#[test]
fn includes_resolve_relative_to_each_source_and_apply_lexical_defaults() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("review.workflow.yaml");
    fs::create_dir(dir.path().join("shared"))?;
    fs::write(
        &root,
        r#"
name: review
description: Draft and review
modelId: base
effortLevel: low
steps:
  - type: include
    id: draft
    path: shared/plan.workflow.yml
  - type: step
    id: check
    agent: reviewer
    modelId: auto
    prompt: "{{plan.output}}"
"#,
    )?;
    fs::write(
        dir.path().join("shared/plan.workflow.yml"),
        r#"
name: plan
modelId: inner
inputs:
  task: prompt
steps:
  - type: include
    id: prepare
    path: prepare.workflow.json
  - type: step
    id: plan
    agent: wf-planner
    effortLevel: high
    prompt: "{{previous.output}}"
"#,
    )?;
    fs::write(
        dir.path().join("shared/prepare.workflow.json"),
        r#"{"name":"prepare","steps":[{"type":"step","id":"start","agent":"planner","prompt":"{{task}}","modelId":"override"}]}"#,
    )?;
    let recipe = load(&root)?;
    assert_eq!(recipe.inputs["task"], "prompt");
    let [Node::Sequence { steps, .. }, Node::Step(check)] = &recipe.nodes[..] else {
        anyhow::bail!("expected a nested sequence and a step")
    };
    let [Node::Sequence { steps, .. }, Node::Step(plan)] = &steps[..] else {
        anyhow::bail!("expected a second nested sequence and a step")
    };
    let [Node::Step(start)] = &steps[..] else {
        anyhow::bail!("expected the included step")
    };
    assert_eq!(start.model_id.as_deref(), Some("override"));
    assert_eq!(start.effort_level.as_deref(), Some("low"));
    assert_eq!(plan.model_id.as_deref(), Some("inner"));
    assert_eq!(plan.effort_level.as_deref(), Some("high"));
    assert_eq!(check.model_id.as_deref(), Some("base"));
    assert_eq!(check.effort_level.as_deref(), Some("low"));
    assert!(check.capture_output);
    Ok(())
}

#[test]
fn includes_reject_cycles_absolute_paths_and_escapes() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("root");
    fs::create_dir(&root)?;
    let outside = dir.path().join("secret.workflow.json");
    fs::write(&outside, LEAF)?;
    let file = root.join("main.workflow.json");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, root.join("alias.workflow.json"))?;
    for include in [
        "../secret.workflow.json",
        outside.to_str().unwrap_or_default(),
        "main.workflow.json",
        "alias.workflow.json",
    ] {
        let source = json!({"name":"main","steps":[{"type":"include","id":"child","path":include}]});
        fs::write(&file, source.to_string())?;
        ensure!(load(&file).is_err(), "unexpectedly accepted {include}");
    }
    Ok(())
}

#[test]
fn only_supported_nodes_and_fields_are_admitted() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("workflow.json");
    let step = json!({"type":"step","id":"one","agent":"reviewer","prompt":"start"});
    for steps in [
        json!([]),
        json!([step, step]),
        json!([{"type":"step","id":"a","agent":"reviewer","prompt":"start","completion":{}}]),
        json!([{"type":"watch","id":"a","handler":"command","config":{}}]),
        json!([{"type":"parallel","id":"a","joinPolicy":"any","branches":[step]}]),
        json!([{"type":"repeat","id":"a","maxIterations":0,"onMaxIterations":"abort","steps":[step]}]),
    ] {
        fs::write(&path, json!({"name":"test","steps":steps}).to_string())?;
        ensure!(load(&path).is_err(), "accepted unsupported steps {steps}");
    }
    Ok(())
}

#[test]
fn repeat_contains_text_matches_the_previous_output() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("loop.workflow.yml");
    fs::write(
        &path,
        r#"
name: loop
steps:
  - type: repeat
    id: retry
    maxIterations: 3
    onMaxIterations: abort
    stopCondition:
      containsText: APPROVED
    steps:
      - type: step
        id: assess
        agent: reviewer
        prompt: Review
"#,
    )?;
    let recipe = load(&path)?;
    let [Node::Repeat { stop_when, .. }] = &recipe.nodes[..] else {
        anyhow::bail!("expected a repeat")
    };
    assert_eq!(stop_when.as_deref(), Some("{{previous.output}} contains APPROVED"));
    Ok(())
}

#[test]
fn duplicate_input_hints_and_artifacts_are_ambiguous() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("main.workflow.json");
    for source in [
        r#"{"name":"sample","inputs":{"task":"file","task":"prompt"},"steps":[{"type":"step","id":"draft","agent":"writer","prompt":"{{task}}"}]}"#,
        r#"{"name":"sample","steps":[{"type":"step","id":"draft","agent":"writer","prompt":"draft","artifacts":{"plan":"a","plan":"b"}}]}"#,
    ] {
        fs::write(&file, source)?;
        ensure!(load(&file).is_err(), "accepted a duplicate mapping key");
    }
    Ok(())
}

#[test]
fn expanded_recipe_is_bounded_and_cannot_inherit_event_authority() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("main.workflow.json");
    let steps: Vec<_> = (0..51)
        .map(|i| json!({"type":"step","id":format!("step{i}"),"agent":"writer","prompt":"draft"}))
        .collect();
    fs::write(&path, json!({"name":"main","steps":steps}).to_string())?;
    ensure!(load(&path).is_err(), "accepted 51 static steps");
    fs::write(
        &path,
        r#"{"name":"main","steps":[{"type":"include","id":"sub","path":"shared.workflow.json"}]}"#,
    )?;
    let child = dir.path().join("shared.workflow.json");
    fs::write(&child, LEAF)?;
    load(&path)?;
    let mut source: serde_json::Value = serde_json::from_str(LEAF)?;
    source["on"] = json!({"github.pull_request":{"repository":"org/repo","actions":["opened"]}});
    fs::write(&child, source.to_string())?;
    ensure!(load(&path).is_err(), "accepted a nested activation rule");
    Ok(())
}

#[test]
fn event_bindings_must_supply_the_exact_recipe_inputs() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("review.workflow.yaml");
    let source = r#"
name: review
inputs:
  title: string
on:
  github.pull_request:
    repository: org/repo
    actions: [opened]
    inputs:
      title: pull_request.title
steps:
  - type: step
    id: review
    agent: reviewer
    prompt: "Review {{title}}"
"#;
    fs::write(&path, source)?;
    ensure!(load(&path)?.on.is_some(), "lost event activation");
    fs::write(
        &path,
        source.replace("title: pull_request.title", "other: pull_request.title"),
    )?;
    ensure!(load(&path).is_err(), "accepted an unmapped input");
    Ok(())
}
