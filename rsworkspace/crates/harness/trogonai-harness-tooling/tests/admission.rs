#![allow(clippy::expect_used, clippy::panic)]

//! What a call has to pass before it runs, and in which order.
//!
//! The order is the whole test. A tool this host cannot run, or a call whose
//! arguments were never going to be accepted, must be refused before the
//! permission gate is consulted: otherwise a call that could never succeed still
//! costs a person a prompt to answer, and answering prompts that do not matter
//! is how people learn to approve without reading.
//!
//! The count of consultations is the other half. A call whose tool declares a
//! change to a file is put to the gate a second time and any other call is not,
//! whatever either is called, so a gate observing how often it was asked
//! observes the whole rule.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::{
    DenialReason, FileMutationTool, PermissionDecision, PermissionGate, PermissionMode, PermissionTarget, Tool,
    ToolAdvertisement, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec, denial_reason, is_permission_denied,
};
use trogonai_harness_host::Host;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{Admission, Dispatcher, Registry};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

/// A tool that records whether it ran, and can decline in each of the ways
/// dispatch has to handle.
struct Probe {
    spec: ToolSpec,
    available: bool,
    rejects: Option<String>,
    changes_a_file: bool,
    ran: Arc<AtomicUsize>,
}

impl Probe {
    fn new(ran: &Arc<AtomicUsize>) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new("probe").expect("static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            available: true,
            rejects: None,
            changes_a_file: false,
            ran: Arc::clone(ran),
        }
    }

    fn unavailable(mut self) -> Self {
        self.available = false;
        self
    }

    fn rejecting(mut self, reason: &str) -> Self {
        self.rejects = Some(reason.to_owned());
        self
    }

    fn named(mut self, name: &str) -> Self {
        self.spec.name = ToolName::new(name).expect("static tool name");
        self
    }

    fn changing_a_file(mut self) -> Self {
        self.changes_a_file = true;
        self
    }

    fn registered(self) -> Arc<dyn Tool> {
        Arc::new(self)
    }
}

#[async_trait(?Send)]
impl Tool for Probe {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.ran.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutcome::text("ran"))
    }

    fn is_available(&self, _host: &Host) -> bool {
        self.available
    }

    fn unavailable_reason(&self, _host: &Host) -> String {
        "no local runtime is installed".to_owned()
    }

    fn validate(&self, _arguments: &serde_json::Value) -> Result<(), String> {
        match &self.rejects {
            Some(reason) => Err(reason.clone()),
            None => Ok(()),
        }
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        self.changes_a_file.then_some(self as &dyn FileMutationTool)
    }
}

impl FileMutationTool for Probe {
    fn mutation_input(&self, _arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        Ok(MutationInput::Write {
            path: "notes.md".to_owned(),
            content: String::new(),
        })
    }
}

/// A gate that counts how often it was asked and denies everything.
struct Counting {
    asked: Arc<AtomicUsize>,
}

impl ToolAdvertisement for Counting {}

#[async_trait]
impl PermissionGate for Counting {
    async fn evaluate(
        &self,
        _spec: &ToolSpec,
        _requires_approval: bool,
        _arguments: &serde_json::Value,
        _context: &ToolContext,
    ) -> PermissionDecision {
        self.asked.fetch_add(1, Ordering::SeqCst);
        PermissionDecision::policy_denied("the gate was asked")
    }
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn call(name: &str, arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("static call id"),
        ToolName::new(name).expect("static tool name"),
        arguments.into(),
    )
}

struct Harness {
    dispatcher: Dispatcher,
    ran: Arc<AtomicUsize>,
    asked: Arc<AtomicUsize>,
}

impl Harness {
    fn around(build: impl FnOnce(Probe) -> Probe) -> Self {
        let ran = Arc::new(AtomicUsize::new(0));
        let asked = Arc::new(AtomicUsize::new(0));
        let registry = Registry::new()
            .with(build(Probe::new(&ran)).registered())
            .expect("registered");
        Self {
            dispatcher: Dispatcher::new(
                registry,
                Arc::new(Counting {
                    asked: Arc::clone(&asked),
                }),
            ),
            ran,
            asked,
        }
    }

    fn dispatch(&self, arguments: &str) -> (ToolStatus, String) {
        let outcome = futures_executor::block_on(self.dispatcher.dispatch(&call("probe", arguments), &context()));
        (outcome.status, outcome.content)
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }

    fn ran(&self) -> usize {
        self.ran.load(Ordering::SeqCst)
    }
}

#[test]
fn a_tool_this_host_cannot_run_is_refused_without_asking_anyone_for_permission() {
    let harness = Harness::around(Probe::unavailable);
    let (status, content) = harness.dispatch("{}");

    assert_eq!(status, ToolStatus::Error);
    assert!(content.contains("no local runtime is installed"), "{content}");
    assert_eq!(harness.asked(), 0, "the gate was consulted anyway");
    assert_eq!(harness.ran(), 0);
}

#[test]
fn arguments_the_tool_rejects_never_reach_the_permission_gate() {
    let harness = Harness::around(|probe| probe.rejecting("path must be absolute"));
    let (status, content) = harness.dispatch(r#"{"path":"relative"}"#);

    assert_eq!(status, ToolStatus::Error);
    assert!(content.contains("path must be absolute"), "{content}");
    assert_eq!(harness.asked(), 0, "the gate judged unvalidated arguments");
    assert_eq!(harness.ran(), 0);
}

#[test]
fn arguments_that_are_not_json_never_reach_the_permission_gate() {
    let harness = Harness::around(|probe| probe);
    let (status, _) = harness.dispatch("{not json");

    assert_eq!(status, ToolStatus::Error);
    assert_eq!(harness.asked(), 0);
    assert_eq!(harness.ran(), 0);
}

#[test]
fn a_call_that_passes_every_check_is_the_one_the_gate_is_asked_about() {
    let harness = Harness::around(|probe| probe);
    let (status, _) = harness.dispatch("{}");

    assert_eq!(status, ToolStatus::Denied);
    assert_eq!(harness.asked(), 1);
    assert_eq!(harness.ran(), 0, "a denied call ran anyway");
}

#[test]
fn admitting_a_call_decides_it_without_running_it() {
    let ran = Arc::new(AtomicUsize::new(0));
    let registry = Registry::new().with(Probe::new(&ran).registered()).expect("registered");
    let dispatcher = Dispatcher::new(registry, Arc::new(trogonai_harness_contracts::AllowAll));
    let context = context();

    let admission = futures_executor::block_on(dispatcher.admit(&call("probe", "{}"), &context));
    let admitted = match admission {
        Admission::Admitted(admitted) => admitted,
        other => panic!("the call should have been admitted, got {other:?}"),
    };
    assert_eq!(admitted.spec().name.as_str(), "probe");
    assert_eq!(admitted.authority().call().as_str(), "c1");
    assert_eq!(admitted.authority().tool().as_str(), "probe");
    assert_eq!(ran.load(Ordering::SeqCst), 0, "admission ran the tool");

    let outcome = futures_executor::block_on(dispatcher.run(
        admitted,
        &ToolName::new("probe").expect("static tool name"),
        &context,
    ));
    assert_eq!(outcome.status, ToolStatus::Success);
    assert_eq!(ran.load(Ordering::SeqCst), 1);
}

#[test]
fn an_admitted_proof_does_not_run_under_another_name() {
    let ran = Arc::new(AtomicUsize::new(0));
    let registry = Registry::new().with(Probe::new(&ran).registered()).expect("registered");
    let dispatcher = Dispatcher::new(registry, Arc::new(trogonai_harness_contracts::AllowAll));
    let context = context();
    let admission = futures_executor::block_on(dispatcher.admit(&call("probe", "{}"), &context));
    let Admission::Admitted(admitted) = admission else {
        panic!("the call should have been admitted");
    };

    let outcome = futures_executor::block_on(dispatcher.run(
        admitted,
        &ToolName::new("other").expect("static tool name"),
        &context,
    ));
    assert_eq!(outcome.status, ToolStatus::Error);
    assert_eq!(ran.load(Ordering::SeqCst), 0);
}

#[test]
fn a_name_nobody_registered_is_reported_apart_from_a_refusal() {
    let ran = Arc::new(AtomicUsize::new(0));
    let registry = Registry::new().with(Probe::new(&ran).registered()).expect("registered");
    let dispatcher = Dispatcher::new(registry, Arc::new(trogonai_harness_contracts::AllowAll));

    let context = context();
    let admission = futures_executor::block_on(dispatcher.admit(&call("nowhere", "{}"), &context));
    assert!(matches!(admission, Admission::Unknown), "{admission:?}");
}

/// A gate that answers the two questions separately and counts each.
struct Staged {
    admission: PermissionDecision,
    execution: PermissionDecision,
    admissions: Arc<AtomicUsize>,
    executions: Arc<AtomicUsize>,
}

impl ToolAdvertisement for Staged {}

#[async_trait]
impl PermissionGate for Staged {
    async fn evaluate(
        &self,
        _spec: &ToolSpec,
        _requires_approval: bool,
        _arguments: &serde_json::Value,
        _context: &ToolContext,
    ) -> PermissionDecision {
        self.admissions.fetch_add(1, Ordering::SeqCst);
        self.admission.clone()
    }

    async fn evaluate_execution(
        &self,
        _spec: &ToolSpec,
        _requires_approval: bool,
        _arguments: &serde_json::Value,
        _context: &ToolContext,
    ) -> PermissionDecision {
        self.executions.fetch_add(1, Ordering::SeqCst);
        self.execution.clone()
    }
}

struct StagedHarness {
    dispatcher: Dispatcher,
    context: ToolContext,
    name: String,
    admissions: Arc<AtomicUsize>,
    executions: Arc<AtomicUsize>,
}

impl StagedHarness {
    /// A tool that declares no change to a file, whatever it is called.
    fn over(name: &str, admission: PermissionDecision, execution: PermissionDecision) -> Self {
        let ran = Arc::new(AtomicUsize::new(0));
        Self::serving(Probe::new(&ran).named(name), admission, execution)
    }

    /// A tool that declares a change to a file, whatever it is called.
    fn changing(name: &str, admission: PermissionDecision, execution: PermissionDecision) -> Self {
        let ran = Arc::new(AtomicUsize::new(0));
        Self::serving(Probe::new(&ran).named(name).changing_a_file(), admission, execution)
    }

    fn serving(probe: Probe, admission: PermissionDecision, execution: PermissionDecision) -> Self {
        let name = probe.spec.name.as_str().to_owned();
        let admissions = Arc::new(AtomicUsize::new(0));
        let executions = Arc::new(AtomicUsize::new(0));
        let registry = Registry::new().with(probe.registered()).expect("registered");
        Self {
            dispatcher: Dispatcher::new(
                registry,
                Arc::new(Staged {
                    admission,
                    execution,
                    admissions: Arc::clone(&admissions),
                    executions: Arc::clone(&executions),
                }),
            ),
            context: context(),
            name,
            admissions,
            executions,
        }
    }

    fn admit(&self) -> Admission<'_> {
        futures_executor::block_on(self.dispatcher.admit(&call(&self.name, "{}"), &self.context))
    }

    fn counts(&self) -> (usize, usize) {
        (
            self.admissions.load(Ordering::SeqCst),
            self.executions.load(Ordering::SeqCst),
        )
    }
}

fn refusal(admission: Admission<'_>) -> (ToolStatus, String) {
    match admission {
        Admission::Refused(outcome) => (outcome.status, outcome.content),
        other => panic!("the call should have been refused, got {other:?}"),
    }
}

#[test]
fn a_call_that_writes_is_asked_about_a_second_time_before_it_is_admitted() {
    let harness = StagedHarness::changing(
        "write_file",
        PermissionDecision::allow("the rules permit it"),
        PermissionDecision::allow("the file is still what it was"),
    );

    assert!(
        matches!(harness.admit(), Admission::Admitted(_)),
        "both answers were yes"
    );
    assert_eq!(harness.counts(), (1, 1));
}

#[test]
fn a_tool_declaring_a_change_under_another_name_is_asked_about_a_second_time() {
    let harness = StagedHarness::changing(
        "patch_file",
        PermissionDecision::allow("the rules permit it"),
        PermissionDecision::allow("the file is still what it was"),
    );

    assert!(matches!(harness.admit(), Admission::Admitted(_)));
    assert_eq!(
        harness.counts(),
        (1, 1),
        "the declaration, not the name, makes the call a change to a file"
    );
}

#[test]
fn a_tool_named_like_a_change_without_declaring_one_is_asked_about_once() {
    let harness = StagedHarness::over(
        "write_file",
        PermissionDecision::allow("the rules permit it"),
        PermissionDecision::policy_denied("must not be asked"),
    );

    assert!(matches!(harness.admit(), Admission::Admitted(_)));
    assert_eq!(harness.counts(), (1, 0), "a name alone changes no file");
}

#[test]
fn a_call_that_only_reads_is_asked_about_once() {
    let harness = StagedHarness::over(
        "probe",
        PermissionDecision::allow("the rules permit it"),
        PermissionDecision::policy_denied("must not be asked"),
    );

    assert!(matches!(harness.admit(), Admission::Admitted(_)));
    assert_eq!(
        harness.counts(),
        (1, 0),
        "a tool that cannot touch the disk was asked to justify touching it"
    );
}

#[test]
fn a_write_the_gate_admits_and_then_refuses_does_not_run() {
    let harness = StagedHarness::changing(
        "write_file",
        PermissionDecision::allow("the rules permit it"),
        PermissionDecision::policy_denied("the file changed underneath the approval"),
    );

    let (status, content) = refusal(harness.admit());
    assert_eq!(status, ToolStatus::Denied);
    assert!(is_permission_denied(&content), "{content}");
    assert_eq!(denial_reason(&content), Some(DenialReason::PolicyDenied));
    assert_eq!(harness.counts(), (1, 1));
}

#[test]
fn an_unanswered_prompt_at_the_second_question_is_refused_like_one_at_the_first() {
    let harness = StagedHarness::changing(
        "write_file",
        PermissionDecision::allow("the rules permit it"),
        PermissionDecision::Ask {
            reason: "writing /w/notes.md needs approval".to_owned(),
            suggested_grants: Vec::new(),
        },
    );

    let (status, content) = refusal(harness.admit());
    assert_eq!(status, ToolStatus::Denied);
    assert!(is_permission_denied(&content), "{content}");
    assert_eq!(
        denial_reason(&content),
        Some(DenialReason::PermissionRequired),
        "an unanswered question is a call still waiting on approval, not one a \
         rule turned down: {content}"
    );
}

#[test]
fn the_kind_of_refusal_survives_into_the_body_the_model_reads() {
    // A person saying no and a rule saying no are different facts, and the model
    // is expected to act differently on them: one is worth explaining back, the
    // other is worth working around. Collapsing both into one body loses that.
    let harness = StagedHarness::changing(
        "write_file",
        PermissionDecision::Deny {
            reason: "you said no".to_owned(),
            denial: DenialReason::UserDenied,
            rule: None,
        },
        PermissionDecision::allow("must not be asked"),
    );

    let (_, content) = refusal(harness.admit());
    assert!(is_permission_denied(&content), "{content}");
    assert_eq!(denial_reason(&content), Some(DenialReason::UserDenied));
    assert!(
        content.contains("write_file"),
        "the body names the call it refused: {content}"
    );
    assert!(
        content.contains("Do not retry unchanged"),
        "a refusal the model cannot act on is one it retries: {content}"
    );
}

#[test]
fn a_write_refused_at_the_first_question_is_never_put_to_the_second() {
    let harness = StagedHarness::changing(
        "write_file",
        PermissionDecision::policy_denied("a rule forbids this path"),
        PermissionDecision::allow("must not be asked"),
    );

    let (status, content) = refusal(harness.admit());
    assert_eq!(status, ToolStatus::Denied);
    assert!(is_permission_denied(&content), "{content}");
    assert!(
        !content.contains("a rule forbids this path"),
        "the gate explains itself to a person; the model is told the kind of \
         refusal and what to do about it: {content}"
    );
    assert_eq!(
        harness.counts(),
        (1, 0),
        "a refused call was carried on to the execution question"
    );
}
