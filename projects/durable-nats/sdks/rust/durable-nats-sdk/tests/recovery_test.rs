//! Runs the shared recovery contract in `conformance/recovery/cases.json`
//! against the Rust local backend and, in an ignored test, a live engine.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use durable_nats_sdk::codec;
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::ARGS_TAG;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{worker_subject, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::wire::{DurablePromise, Value};
use durable_nats_sdk::worker::{process_task, Registry};
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

const LOCAL_OPERATIONS: [&str; 12] = [
    "promise.get",
    "promise.create",
    "promise.settle",
    "promise.register_listener",
    "promise.register_callback",
    "task.get",
    "task.create",
    "task.acquire",
    "task.release",
    "task.suspend",
    "task.fulfill",
    "task.heartbeat",
];

#[derive(Debug, Deserialize)]
struct Fixture {
    schema: u32,
    #[allow(dead_code)]
    description: String,
    cases: Vec<RecoveryCase>,
}

#[derive(Debug, Deserialize)]
struct RecoveryCase {
    id: String,
    title: String,
    workflow: Workflow,
    injection: Injection,
    expect: Expect,
}

#[derive(Debug, Deserialize)]
struct Workflow {
    name: String,
    shape: Shape,
    steps: Vec<RecoveryStep>,
    input: Option<WorkflowInput>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
enum Shape {
    #[serde(rename = "step-then-external-wait")]
    StepThenExternalWait,
    #[serde(rename = "external-wait")]
    ExternalWait,
    #[serde(rename = "step")]
    Step,
    #[serde(rename = "nested-step-then-external-wait")]
    NestedStepThenExternalWait,
}

#[derive(Debug, Deserialize)]
struct WorkflowInput {
    param: JsonValue,
}

#[derive(Debug, Clone, Deserialize)]
struct RecoveryStep {
    id: String,
    kind: StepKind,
    provider: Option<String>,
    wait: Option<String>,
    result: Option<JsonValue>,
    #[serde(rename = "childSteps")]
    child_steps: Option<Vec<RecoveryStep>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
enum StepKind {
    #[serde(rename = "step")]
    Step,
    #[serde(rename = "external")]
    External,
}

#[derive(Debug, Deserialize)]
struct Injection {
    #[allow(dead_code)]
    #[serde(rename = "crashAt")]
    crash_at: String,
    #[allow(dead_code)]
    restart: String,
    #[serde(rename = "preSettle")]
    pre_settle: Option<Vec<Settlement>>,
    #[serde(rename = "settleAfterRestart")]
    settle_after_restart: Option<Settlement>,
    #[serde(rename = "redeliverAfterRestart")]
    redeliver_after_restart: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct Settlement {
    wait: String,
    value: JsonValue,
}

#[derive(Debug, Deserialize)]
struct Expect {
    #[serde(rename = "rootState")]
    root_state: String,
    result: Option<JsonValue>,
    error: Option<ExpectedError>,
    #[serde(rename = "stepExecutions")]
    step_executions: HashMap<String, u64>,
    #[serde(rename = "providerCalls")]
    provider_calls: HashMap<String, u64>,
}

#[derive(Debug, Deserialize)]
struct ExpectedError {
    #[serde(rename = "workflowError")]
    workflow_error: String,
    field: String,
}

#[derive(Debug)]
struct Observation {
    root_state: String,
    result: Option<JsonValue>,
    error: Option<ObservedError>,
    step_executions: HashMap<String, u64>,
    provider_calls: HashMap<String, u64>,
}

#[derive(Debug)]
struct ObservedError {
    workflow_error: Option<String>,
    field: Option<String>,
}

#[derive(Clone)]
enum RunMode {
    Local,
    Live { nats_url: String, http_url: String },
}

#[derive(Clone)]
struct RunData {
    root_id: String,
    step_executions: Arc<Mutex<HashMap<String, u64>>>,
    provider_calls: Arc<Mutex<HashMap<String, u64>>>,
}

fn fixture() -> Fixture {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../conformance/recovery/cases.json"
    );
    let raw = std::fs::read_to_string(path).expect("read recovery fixture");
    let fixture: Fixture = serde_json::from_str(&raw).expect("parse recovery fixture");
    assert_eq!(fixture.schema, 1);
    fixture
}

fn flatten_steps(steps: &[RecoveryStep]) -> Vec<RecoveryStep> {
    steps
        .iter()
        .flat_map(|step| {
            let mut all = vec![step.clone()];
            if let Some(children) = &step.child_steps {
                all.extend(flatten_steps(children));
            }
            all
        })
        .collect()
}

fn wait_id(root_id: &str, wait: &str) -> String {
    format!("{root_id}.wait.{wait}")
}

fn provider_name(step_id: &str) -> String {
    format!("provider.{step_id}")
}

fn child_name(step_id: &str) -> String {
    format!("child.{step_id}")
}

fn bump(counter: &Mutex<HashMap<String, u64>>, key: &str) {
    let mut counter = counter.lock().expect("counter poisoned");
    *counter.entry(key.to_owned()).or_insert(0) += 1;
}

fn decode_value(value: &Value) -> Result<JsonValue> {
    Ok(codec::decode::<JsonValue>(value)?.unwrap_or(JsonValue::Null))
}

fn run_step<'a>(
    ctx: &'a Context,
    step: &'a RecoveryStep,
    data: &'a RunData,
) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>> {
    Box::pin(async move {
        match step.kind {
            StepKind::External => {
                let wait = step
                    .wait
                    .as_deref()
                    .ok_or_else(|| ClientError::Terminal("external step has no wait".into()))?;
                ctx.external(&wait_id(&data.root_id, wait)).await
            }
            StepKind::Step => {
                if step
                    .child_steps
                    .as_ref()
                    .is_some_and(|children| !children.is_empty())
                {
                    return ctx.step(&child_name(&step.id), vec![]).await;
                }
                ctx.step(&provider_name(&step.id), vec![]).await
            }
        }
    })
}

fn register_step(registry: &mut Registry, step: &RecoveryStep, data: &RunData) {
    if step.kind != StepKind::Step {
        return;
    }
    if let Some(children) = step.child_steps.as_ref().filter(|c| !c.is_empty()) {
        let name = child_name(&step.id);
        let step_id = step.id.clone();
        let closure_children = children.clone();
        let closure_data = data.clone();
        registry.register(name, move |ctx, _args| {
            let step_id = step_id.clone();
            let children = closure_children.clone();
            let data = closure_data.clone();
            async move {
                bump(&data.step_executions, &step_id);
                let mut results = serde_json::Map::new();
                for child in &children {
                    let value = run_step(&ctx, child, &data).await?;
                    results.insert(child.id.clone(), decode_value(&value)?);
                }
                codec::encode(&JsonValue::Object(results))
            }
        });
        for child in children {
            register_step(registry, child, data);
        }
        return;
    }

    let provider = step
        .provider
        .clone()
        .unwrap_or_else(|| panic!("step {} has no provider", step.id));
    let name = provider_name(&step.id);
    let step_id = step.id.clone();
    let result = step.result.clone().unwrap_or(JsonValue::Null);
    let data = data.clone();
    registry.register(name, move |_ctx, _args| {
        let step_id = step_id.clone();
        let provider = provider.clone();
        let result = result.clone();
        let data = data.clone();
        async move {
            bump(&data.step_executions, &step_id);
            bump(&data.provider_calls, &provider);
            codec::encode(&result)
        }
    });
}

fn build_registry(case: &RecoveryCase, data: &RunData) -> Arc<Registry> {
    let mut registry = Registry::new();
    for step in &case.workflow.steps {
        register_step(&mut registry, step, data);
    }

    let steps = case.workflow.steps.clone();
    let data = data.clone();
    registry.register(case.workflow.name.clone(), move |ctx, _args| {
        let steps = steps.clone();
        let data = data.clone();
        async move {
            let mut results = serde_json::Map::new();
            for step in &steps {
                let value = run_step(&ctx, step, &data).await?;
                results.insert(step.id.clone(), decode_value(&value)?);
            }
            let result = if steps.len() == 1 {
                results
                    .into_iter()
                    .next()
                    .map(|(_, value)| value)
                    .unwrap_or(JsonValue::Null)
            } else {
                JsonValue::Object(results)
            };
            codec::encode(&result)
        }
    });
    Arc::new(registry)
}

fn counters_for(case: &RecoveryCase) -> (HashMap<String, u64>, HashMap<String, u64>) {
    let steps = flatten_steps(&case.workflow.steps);
    let mut step_executions = HashMap::new();
    let mut provider_calls = HashMap::new();
    for step in steps {
        if step.kind == StepKind::Step {
            step_executions.insert(step.id.clone(), 0);
        }
        if let Some(provider) = step.provider {
            provider_calls.insert(provider, 0);
        }
    }
    (step_executions, provider_calls)
}

fn ensure_local_operations_with(
    network: &LocalNetwork,
    operations: &[&str],
) -> std::result::Result<(), String> {
    let missing: Vec<&str> = operations
        .iter()
        .copied()
        .filter(|operation| !network.supports_operation(operation))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "local backend capability gap: unsupported operations {missing:?}"
        ))
    }
}

fn ensure_local_operations(network: &LocalNetwork) -> std::result::Result<(), String> {
    ensure_local_operations_with(network, &LOCAL_OPERATIONS)
}

async fn wait_for_promise(
    promises: &PromiseClient,
    id: &str,
    predicate: impl Fn(&DurablePromise) -> bool,
) -> std::result::Result<DurablePromise, String> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match promises.get(id).await {
            Ok(promise) if predicate(&promise) => return Ok(promise),
            Ok(_) => {}
            Err(ClientError::ServerError { code: 404, .. }) => {}
            Err(error) => return Err(format!("read {id}: {error}")),
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {id}"));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn settle_wait(
    promises: &PromiseClient,
    root_id: &str,
    settlement: &Settlement,
) -> std::result::Result<(), String> {
    let id = wait_id(root_id, &settlement.wait);
    match promises
        .create(CreateOptions::new(&id, i64::MAX).tag("workflow:external", "true"))
        .await
    {
        Ok(_) => {}
        Err(error) => return Err(format!("create wait {id}: {error}")),
    }
    let value = codec::encode(&settlement.value).map_err(|error| error.to_string())?;
    promises
        .resolve(&id, value)
        .await
        .map_err(|error| format!("settle wait {id}: {error}"))?;
    Ok(())
}

async fn run_attempt(
    transport: &Arc<Transport>,
    registry: &Arc<Registry>,
    root_id: &str,
    pid: &str,
) -> std::result::Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(15);
    let version = loop {
        match transport.send("task.get", json!({ "id": root_id })).await {
            Ok(response) => break response.data["task"]["version"].as_i64().unwrap_or(0) as i32,
            Err(ClientError::ServerError { code: 404, .. }) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => return Err(format!("task.get {root_id}: {error}")),
        }
    };
    match process_task(
        registry.clone(),
        transport.clone(),
        root_id,
        version,
        pid,
        60_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    {
        Ok(()) => Ok(()),
        Err(ClientError::ServerError {
            code: 404 | 409, ..
        }) => Ok(()),
        Err(error) => Err(format!("process {root_id}: {error}")),
    }
}

async fn run_recovery_case(
    mode: RunMode,
    case: &RecoveryCase,
) -> std::result::Result<Observation, String> {
    let group = format!("recovery-{}", case.id);
    let root_id = format!("{group}-root");
    let (step_executions, provider_calls) = counters_for(case);
    let data = RunData {
        root_id: root_id.clone(),
        step_executions: Arc::new(Mutex::new(step_executions)),
        provider_calls: Arc::new(Mutex::new(provider_calls)),
    };
    let registry = build_registry(case, &data);

    let transport = match &mode {
        RunMode::Local => {
            let network = Arc::new(LocalNetwork::new());
            ensure_local_operations(&network)?;
            Arc::new(Transport::new(network, group.clone()))
        }
        RunMode::Live { nats_url, http_url } => Arc::new(Transport::new(
            Arc::new(ConnectNetwork::new(nats_url, group.clone(), http_url)),
            group.clone(),
        )),
    };
    let promises = PromiseClient::new(transport.clone());

    let param = match &case.workflow.input {
        Some(input) => serde_json::from_value(input.param.clone())
            .map_err(|error| format!("case {} input param: {error}", case.id))?,
        None => codec::encode(&Vec::<Value>::new()).map_err(|error| error.to_string())?,
    };
    let target = format!("nats://{}", worker_subject(&group));
    promises
        .create(
            CreateOptions::new(&root_id, i64::MAX)
                .param(param)
                .tag("workflow:fn", &case.workflow.name)
                .tag("workflow:target", &target)
                .tag(ARGS_TAG, "fixture"),
        )
        .await
        .map_err(|error| format!("create root {}: {error}", case.id))?;

    for settlement in case.injection.pre_settle.as_deref().unwrap_or_default() {
        settle_wait(&promises, &root_id, settlement).await?;
    }

    run_attempt(&transport, &registry, &root_id, "worker-1").await?;

    match case.workflow.shape {
        Shape::Step => {
            wait_for_promise(&promises, &root_id, |promise| promise.state != "pending").await?;
            if case.injection.redeliver_after_restart == Some(true) {
                run_attempt(&transport, &registry, &root_id, "worker-2").await?;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        Shape::ExternalWait => {
            wait_for_promise(&promises, &root_id, |promise| promise.state != "pending").await?;
        }
        Shape::StepThenExternalWait | Shape::NestedStepThenExternalWait => {
            let external_index = case
                .workflow
                .steps
                .iter()
                .position(|step| step.kind == StepKind::External)
                .ok_or_else(|| format!("case {} has no external wait", case.id))?;
            let external = &case.workflow.steps[external_index];
            let external_id = wait_id(
                &root_id,
                external
                    .wait
                    .as_deref()
                    .ok_or_else(|| format!("case {} external step has no wait", case.id))?,
            );
            wait_for_promise(&promises, &external_id, |promise| {
                promise.state == "pending"
            })
            .await?;
            for (index, step) in case.workflow.steps[..external_index].iter().enumerate() {
                if step.kind == StepKind::Step {
                    wait_for_promise(&promises, &format!("{root_id}/{index}"), |promise| {
                        promise.state != "pending"
                    })
                    .await?;
                }
            }

            let settlement = case
                .injection
                .settle_after_restart
                .as_ref()
                .ok_or_else(|| format!("case {} has no settlement after restart", case.id))?;
            settle_wait(&promises, &root_id, settlement).await?;
            run_attempt(&transport, &registry, &root_id, "worker-2").await?;
            wait_for_promise(&promises, &root_id, |promise| promise.state != "pending").await?;
        }
    }

    let root = promises
        .get(&root_id)
        .await
        .map_err(|error| format!("get root {}: {error}", case.id))?;
    let result = if root.state == "resolved" {
        Some(decode_value(&root.value).map_err(|error| error.to_string())?)
    } else {
        None
    };
    let error = if root.state == "rejected" {
        let headers = root.value.headers.clone().unwrap_or_default();
        Some(ObservedError {
            workflow_error: headers.get("workflow:error").cloned(),
            field: headers.get("workflow:decode_field").cloned(),
        })
    } else {
        None
    };
    let step_executions = data.step_executions.lock().expect("counter").clone();
    let provider_calls = data.provider_calls.lock().expect("counter").clone();
    Ok(Observation {
        root_state: root.state,
        result,
        error,
        step_executions,
        provider_calls,
    })
}

fn check(case: &RecoveryCase, observed: &Observation) {
    assert_eq!(
        observed.root_state, case.expect.root_state,
        "case {} ({}) root state",
        case.id, case.title
    );
    if let Some(expected) = &case.expect.result {
        assert_eq!(
            observed.result.as_ref(),
            Some(expected),
            "case {} result",
            case.id
        );
    }
    if let Some(expected) = &case.expect.error {
        let observed = observed.error.as_ref().expect("expected error");
        assert_eq!(
            observed.workflow_error.as_deref(),
            Some(expected.workflow_error.as_str()),
            "case {} workflow error",
            case.id
        );
        assert_eq!(
            observed.field.as_deref(),
            Some(expected.field.as_str()),
            "case {} error field",
            case.id
        );
    }
    assert_eq!(
        observed.step_executions, case.expect.step_executions,
        "case {} step executions",
        case.id
    );
    assert_eq!(
        observed.provider_calls, case.expect.provider_calls,
        "case {} provider calls",
        case.id
    );
}

#[tokio::test]
async fn local_recovery_cases() {
    for case in fixture().cases {
        let observed = run_recovery_case(RunMode::Local, &case)
            .await
            .unwrap_or_else(|error| panic!("case {}: {error}", case.id));
        check(&case, &observed);
    }
}

#[test]
fn unrecognized_case_shapes_fail_the_runner() {
    let raw = r#"{
        "schema": 1,
        "description": "invalid",
        "cases": [{
            "id": "bad",
            "title": "bad",
            "workflow": { "name": "bad", "shape": "unknown-shape", "steps": [] },
            "injection": { "crashAt": "none", "restart": "none" },
            "expect": {
                "rootState": "resolved",
                "stepExecutions": {},
                "providerCalls": {}
            }
        }]
    }"#;
    assert!(serde_json::from_str::<Fixture>(raw).is_err());
}

#[tokio::test]
async fn local_runner_reports_capability_gaps_instead_of_passing() {
    let network = LocalNetwork::new();
    let error = ensure_local_operations_with(&network, &["unknown.operation"])
        .expect_err("an unknown operation is unsupported locally");
    assert!(error.contains("unknown.operation"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_recovery_cases() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let mode = RunMode::Live {
        nats_url: live.nats_url().to_owned(),
        http_url: live.http_url(),
    };
    for case in fixture().cases {
        let observed = run_recovery_case(mode.clone(), &case)
            .await
            .unwrap_or_else(|error| panic!("case {}: {error}", case.id));
        check(&case, &observed);
    }
    live.close().await.expect("close live engine");
}
