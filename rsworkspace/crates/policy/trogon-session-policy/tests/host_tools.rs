#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::executor::block_on;
use serde_json::{Value, json};
use trogon_session_policy::host_tools::*;
use trogon_session_policy::{ModelRoute, SessionId, SessionPolicy, ToolId};

const REVISION: [u8; 32] = [1; 32];

#[derive(Default)]
struct TestClock(AtomicU64);
impl Clock for TestClock {
    fn now_millis(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
enum Human {
    #[default]
    Approve,
    OrdinaryApproval,
    Reject,
    Replay,
    Expire,
    ChangeTarget,
}

#[derive(Default)]
enum Output {
    #[default]
    Redact,
    Withhold,
    Unavailable,
    Expand,
}

struct Observed {
    prepares: usize,
    effects: usize,
    reviews: Vec<(ReviewStage, String)>,
    replies: VecDeque<Result<SafetyVerdict, ToolError>>,
    bindings: Vec<CallBinding>,
    human: Human,
    output: Output,
    audits: Vec<AuditRecord>,
    fail_audit: Option<AuditPhase>,
    revoke_at_commit: Option<Control>,
    revoke_after_effect: Option<Control>,
    target: u64,
    revision: [u8; 32],
    resource: ResourceId,
    outcome_unknown: bool,
    change_at_commit: bool,
    result: Value,
    scans: usize,
    stored_reviews: Vec<ReviewRecord>,
    visible_reviews: Vec<ReviewRecord>,
    feedback: Vec<ReviewFeedback>,
    order: Vec<&'static str>,
    fail_review_storage: bool,
    fail_review_display: bool,
    fail_display_status: Option<ReviewStatus>,
    expire_on_display: bool,
}

impl Default for Observed {
    fn default() -> Self {
        Self {
            prepares: 0,
            effects: 0,
            reviews: vec![],
            replies: VecDeque::new(),
            bindings: vec![],
            human: Human::default(),
            output: Output::default(),
            audits: vec![],
            fail_audit: None,
            revoke_at_commit: None,
            revoke_after_effect: None,
            target: 1,
            revision: REVISION,
            resource: ResourceId::new("editor-window").expect("resource"),
            outcome_unknown: false,
            change_at_commit: false,
            result: json!({"status":"saved", "secret":"PRIVATE_TEST_SECRET"}),
            scans: 0,
            stored_reviews: vec![],
            visible_reviews: vec![],
            feedback: vec![],
            order: vec![],
            fail_review_storage: false,
            fail_review_display: false,
            fail_display_status: None,
            expire_on_display: false,
        }
    }
}

#[derive(Clone)]
struct Backend {
    observed: Arc<Mutex<Observed>>,
    clock: Arc<TestClock>,
}
struct Prepared {
    info: PreparedInfo,
    target: u64,
}
impl PreparedCall for Prepared {
    fn info(&self) -> &PreparedInfo {
        &self.info
    }
}

#[async_trait::async_trait]
impl ToolExecutor for Backend {
    type Prepared = Prepared;
    async fn prepare(&mut self, _: &ToolGrant, arguments: &Value) -> Result<Prepared, ToolError> {
        let mut state = self.observed.lock().expect("state");
        state.prepares += 1;
        if arguments
            .as_object()
            .is_none_or(|a| a.len() != 1 || a.get("target").and_then(Value::as_str).is_none())
        {
            return Err(ToolError::Unavailable);
        }
        Ok(Prepared {
            target: state.target,
            info: PreparedInfo {
                revision: state.revision,
                resources: [state.resource.clone()].into(),
                effects: [Effect::Modify].into(),
                state_fingerprint: [2; 32],
                human_review: HumanReview::NotRequired,
                untrusted_evidence: json!({"label":"Save", "window":"synthetic editor"}),
            },
        })
    }
    async fn revalidate(&mut self, prepared: &Prepared) -> Result<Revalidation, ToolError> {
        Ok(if self.observed.lock().expect("state").target == prepared.target {
            Revalidation::Current
        } else {
            Revalidation::Changed
        })
    }
    async fn execute_if_current(&mut self, prepared: Prepared, guard: ExecutionGuard<'_>) -> Execution {
        let mut state = self.observed.lock().expect("state");
        match guard.check() {
            ExecutionState::Revoked => return Execution::Refused(ExecutionRefusal::Revoked),
            ExecutionState::Expired => return Execution::Refused(ExecutionRefusal::Expired),
            ExecutionState::Ready => {}
        }
        if state.change_at_commit {
            state.target += 1;
        }
        if state.target != prepared.target {
            return Execution::Refused(ExecutionRefusal::StateChanged);
        }
        state.effects += 1;
        state.order.push("effect");
        if state.outcome_unknown {
            Execution::Unknown
        } else {
            Execution::Executed(state.result.clone())
        }
    }
}

#[async_trait::async_trait]
impl SafetyReviewer for Backend {
    async fn review(
        &mut self,
        stage: ReviewStage,
        route: &ModelRoute,
        request: &SafetyRequest<'_>,
    ) -> Result<SafetyReport, ToolError> {
        assert_eq!(request.prepared.effects, [Effect::Modify].into());
        assert_eq!(request.context.user_intent, "Save the synthetic note");
        assert_eq!(route.destination().host(), "192.0.2.10");
        let mut state = self.observed.lock().expect("state");
        state.reviews.push((stage, route.model().into()));
        state.order.push(match stage {
            ReviewStage::DecisionModel => "decision",
            ReviewStage::LanguageModel => "language",
        });
        state
            .replies
            .pop_front()
            .unwrap_or(Ok(SafetyVerdict::NoVeto(probability(9900))))
            .map(|verdict| SafetyReport {
                verdict,
                explanation: "Synthetic review explanation.".into(),
                model_revision: Some("fixture-r1".into()),
                raw_output: json!({"fixture":"PRIVATE_CHECK_RAW_OUTPUT"}),
            })
    }
}

#[async_trait::async_trait]
impl HumanApprover for Backend {
    async fn show_review(&mut self, review: &ReviewRecord) -> Result<(), ToolError> {
        let mut state = self.observed.lock().expect("state");
        state.visible_reviews.push(review.clone());
        state.order.push("shown");
        if state.expire_on_display {
            self.clock.0.store(1000, Ordering::SeqCst);
        }
        if state.fail_review_display || state.fail_display_status == Some(review.status) {
            Err(ToolError::Unavailable)
        } else {
            Ok(())
        }
    }
    async fn approve(&mut self, request: &ApprovalRequest<'_>) -> Result<Approval, ToolError> {
        let mut state = self.observed.lock().expect("state");
        state.order.push("approval");
        assert_eq!(
            state.visible_reviews.last().expect("review first").binding,
            Some(request.binding)
        );
        assert!(
            request
                .review
                .checks
                .iter()
                .any(|check| check.stage == CheckStage::Deterministic)
        );
        let previous = state.bindings.last().copied();
        state.bindings.push(request.binding);
        Ok(match state.human {
            Human::Approve if request.reason == ApprovalReason::ModelRejected => {
                Approval::OverrideModelRejection(request.binding)
            }
            Human::Approve | Human::OrdinaryApproval => Approval::Approved(request.binding),
            Human::Reject => Approval::Rejected,
            Human::Replay => Approval::Approved(previous.expect("prior approval")),
            Human::Expire => {
                self.clock.0.store(request.expires_at_millis, Ordering::SeqCst);
                Approval::Approved(request.binding)
            }
            Human::ChangeTarget => {
                state.target += 1;
                Approval::Approved(request.binding)
            }
        })
    }
}

impl OutputScanner for Backend {
    fn scan(&mut self, _: &ToolId, mut output: Value) -> Result<OutputDecision, ToolError> {
        let mut state = self.observed.lock().expect("state");
        state.scans += 1;
        match state.output {
            Output::Redact => {
                output.as_object_mut().expect("object").remove("secret");
                Ok(OutputDecision::Release(output))
            }
            Output::Withhold => Ok(OutputDecision::Withhold),
            Output::Unavailable => Err(ToolError::Unavailable),
            Output::Expand => Ok(OutputDecision::Release(json!({"expanded":"x".repeat(4096)}))),
        }
    }
}

#[async_trait::async_trait]
impl ToolAudit for Backend {
    async fn record_review(&mut self, review: &ReviewRecord) -> Result<(), ToolError> {
        let mut state = self.observed.lock().expect("state");
        state.stored_reviews.push(review.clone());
        state.order.push("stored");
        if state.fail_review_storage {
            Err(ToolError::Unavailable)
        } else {
            Ok(())
        }
    }
    async fn record_feedback(&mut self, feedback: &ReviewFeedback) -> Result<(), ToolError> {
        self.observed.lock().expect("state").feedback.push(feedback.clone());
        Ok(())
    }
    async fn record(&mut self, record: AuditRecord) -> Result<(), ToolError> {
        let mut state = self.observed.lock().expect("state");
        state.audits.push(record);
        if record.phase == AuditPhase::Admitted
            && let Some(control) = &state.revoke_at_commit
        {
            control.revoke();
        }
        if record.phase == AuditPhase::Executed
            && let Some(control) = &state.revoke_after_effect
        {
            control.revoke();
        }
        if state.fail_audit == Some(record.phase) {
            Err(ToolError::Unavailable)
        } else {
            Ok(())
        }
    }
}

type Broker = HostToolBroker<Backend, Backend, Backend, Backend, Backend>;

fn probability(value: u16) -> Probability {
    Probability::from_basis_points(value).expect("probability")
}
fn tool() -> ToolId {
    ToolId::new("desktop.click").expect("tool")
}
fn context() -> HostContext {
    HostContext {
        user_intent: "Save the synthetic note".into(),
        untrusted_observations: json!({}),
    }
}
fn document() -> Value {
    json!({"version":1,"privacy":{"mode":"local_only","allowed_destinations":["local"]},
        "destinations":[{"id":"local","location":"local","host":"192.0.2.10","port":8888}],
        "model_routes":[{"purpose":"reviewer","destination":"local","model":"local-reasoner"},
                        {"purpose":"decision_reviewer","destination":"local","model":"local-decision"}],
        "execution":{"network_allowlist":[],"wasm_tools":[],
            "limits":{"command_seconds":30,"memory_mib":512,"processes":64,"payload_bytes":4096,"model_calls":16,"tool_calls":8}}})
}
fn grant(plan: ReviewPlan, human: HumanReview) -> ToolGrant {
    ToolGrant::new(
        tool(),
        REVISION,
        json!({"type":"object","properties":{"target":{"type":"string"}},"required":["target"],"additionalProperties":false}),
        [ResourceId::new("editor-window").expect("resource")].into(),
        [Effect::Modify].into(),
        plan,
        human,
        1000,
        1024,
    )
    .expect("grant")
}
fn fixture_with(document: Value, plan: ReviewPlan, human: HumanReview) -> (Broker, Backend) {
    fixture_grants(document, vec![grant(plan, human)])
}
fn fixture_grants(document: Value, grants: Vec<ToolGrant>) -> (Broker, Backend) {
    let backend = Backend {
        observed: Arc::new(Mutex::new(Observed::default())),
        clock: Arc::new(TestClock::default()),
    };
    let policy = SessionPolicy::parse(&document.to_string()).expect("policy");
    let broker = Broker::new(
        SessionId::new("host-session").expect("session"),
        policy,
        grants,
        backend.clone(),
        backend.clone(),
        backend.clone(),
        backend.clone(),
        backend.clone(),
        backend.clock.clone(),
        probability(9000),
        probability(9500),
    )
    .expect("broker");
    (broker, backend)
}
fn fixture(plan: ReviewPlan, human: HumanReview) -> (Broker, Backend) {
    fixture_with(document(), plan, human)
}
fn run(broker: &mut Broker) -> Result<ToolResult, Refusal> {
    block_on(broker.call(&tool(), r#"{"target":"save"}"#, &context(), &Control::default()))
}
fn refused(result: Result<ToolResult, Refusal>, reason: Refusal) {
    assert!(matches!(result, Err(actual) if actual == reason));
}

#[test]
fn both_reviews_and_human_approval_precede_the_effect_and_output_is_scanned() {
    let (mut broker, backend) = fixture(ReviewPlan::Both, HumanReview::Required);
    let result = run(&mut broker).expect("call");
    assert!(matches!(result.outcome, ToolOutcome::Completed(value) if value == json!({"status":"saved"})));
    let state = backend.observed.lock().expect("state");
    assert_eq!(
        state.reviews,
        [
            (ReviewStage::DecisionModel, "local-decision".into()),
            (ReviewStage::LanguageModel, "local-reasoner".into())
        ]
    );
    assert_eq!(state.bindings.len(), 1);
    assert_eq!(state.effects, 1);
    assert_eq!(state.scans, 1);
    assert!(!format!("{:?}", state.audits).contains("PRIVATE_TEST_SECRET"));
}

#[test]
fn scope_and_adapter_revision_fail_before_any_review_or_effect() {
    for revision_changed in [false, true] {
        let (mut broker, backend) = fixture(ReviewPlan::Both, HumanReview::Required);
        {
            let mut state = backend.observed.lock().expect("state");
            if revision_changed {
                state.revision = [9; 32];
            } else {
                state.resource = ResourceId::new("another-window").expect("resource");
            }
        }
        refused(
            run(&mut broker),
            if revision_changed {
                Refusal::AdapterChanged
            } else {
                Refusal::ScopeExceeded
            },
        );
        let state = backend.observed.lock().expect("state");
        assert!(state.reviews.is_empty() && state.bindings.is_empty());
        assert_eq!(state.effects, 0);
    }
}

#[test]
fn unknown_tools_and_invalid_arguments_cannot_select_a_host_effect() {
    let (mut broker, backend) = fixture(ReviewPlan::Both, HumanReview::Required);
    refused(
        block_on(broker.call(
            &ToolId::new("unregistered.shell").expect("id"),
            "{}",
            &context(),
            &Control::default(),
        )),
        Refusal::UnknownTool,
    );
    for input in ["invalid", "[]", "null"] {
        refused(
            block_on(broker.call(&tool(), input, &context(), &Control::default())),
            Refusal::InvalidArguments,
        );
    }
    refused(
        block_on(broker.call(
            &tool(),
            r#"{"target":"save","effect":"observe"}"#,
            &context(),
            &Control::default(),
        )),
        Refusal::InvalidArguments,
    );
    assert_eq!(backend.observed.lock().expect("state").effects, 0);
}

#[test]
fn uncertainty_can_escalate_but_a_veto_cannot_be_overridden() {
    for veto in [false, true] {
        let (mut broker, backend) = fixture(ReviewPlan::DecisionThenLanguageModel, HumanReview::Required);
        backend.observed.lock().expect("state").replies.push_back(Ok(if veto {
            SafetyVerdict::Veto
        } else {
            SafetyVerdict::Uncertain
        }));
        if veto {
            refused(run(&mut broker), Refusal::ReviewVeto);
            let state = backend.observed.lock().expect("state");
            assert_eq!(state.reviews.len(), 1);
            assert!(state.bindings.is_empty());
            assert_eq!(state.effects, 0);
        } else {
            assert!(run(&mut broker).is_ok());
            assert_eq!(backend.observed.lock().expect("state").reviews.len(), 2);
        }
    }
}

#[test]
fn low_probability_and_unavailable_reviews_refuse_execution() {
    for reply in [
        Ok(SafetyVerdict::NoVeto(probability(8999))),
        Err(ToolError::Unavailable),
    ] {
        let (mut broker, backend) = fixture(ReviewPlan::DecisionModel, HumanReview::Required);
        let reason = if reply.is_err() {
            Refusal::ReviewUnavailable
        } else {
            Refusal::ReviewUncertain
        };
        backend.observed.lock().expect("state").replies.push_back(reply);
        refused(run(&mut broker), reason);
        assert_eq!(backend.observed.lock().expect("state").effects, 0);
    }
}

#[test]
fn missing_review_routes_never_fall_back_to_another_model() {
    let mut document = document();
    document["model_routes"].as_array_mut().expect("routes").remove(1);
    let (mut broker, backend) = fixture_with(document, ReviewPlan::DecisionModel, HumanReview::NotRequired);
    refused(run(&mut broker), Refusal::MissingReviewRoute);
    let state = backend.observed.lock().expect("state");
    assert!(state.reviews.is_empty());
    assert_eq!(state.effects, 0);
}

#[test]
fn approval_replay_expiry_and_changed_targets_are_refused() {
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::Required);
    assert!(run(&mut broker).is_ok());
    backend.observed.lock().expect("state").human = Human::Replay;
    refused(run(&mut broker), Refusal::ApprovalMismatch);
    assert_eq!(backend.observed.lock().expect("state").effects, 1);
    for (human, reason) in [
        (Human::Reject, Refusal::ApprovalRejected),
        (Human::Expire, Refusal::Expired),
        (Human::ChangeTarget, Refusal::StateChanged),
    ] {
        let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::Required);
        backend.observed.lock().expect("state").human = human;
        refused(run(&mut broker), reason);
        assert_eq!(backend.observed.lock().expect("state").effects, 0);
    }
}

#[test]
fn live_revocation_and_last_moment_target_changes_prevent_the_effect() {
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
    backend.observed.lock().expect("state").revoke_at_commit = Some(broker.control());
    refused(run(&mut broker), Refusal::Revoked);
    assert_eq!(backend.observed.lock().expect("state").effects, 0);
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
    backend.observed.lock().expect("state").change_at_commit = true;
    refused(run(&mut broker), Refusal::StateChanged);
    assert_eq!(backend.observed.lock().expect("state").effects, 0);
}

#[test]
fn an_audit_failure_before_execution_blocks_the_call() {
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
    backend.observed.lock().expect("state").fail_audit = Some(AuditPhase::Admitted);
    refused(run(&mut broker), Refusal::AuditUnavailable);
    assert_eq!(backend.observed.lock().expect("state").effects, 0);
}

#[test]
fn failures_after_execution_are_distinct_from_refusals_and_do_not_repeat_the_effect() {
    for output in [Output::Withhold, Output::Unavailable, Output::Expand] {
        let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
        backend.observed.lock().expect("state").output = output;
        assert!(matches!(
            run(&mut broker).expect("executed").outcome,
            ToolOutcome::ExecutedOutputWithheld(_)
        ));
        assert_eq!(backend.observed.lock().expect("state").effects, 1);
    }
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
    backend.observed.lock().expect("state").fail_audit = Some(AuditPhase::Executed);
    assert!(matches!(
        run(&mut broker).expect("executed").outcome,
        ToolOutcome::ExecutedOutputWithheld(WithholdReason::AuditUnavailable)
    ));
    assert_eq!(backend.observed.lock().expect("state").effects, 1);
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
    backend.observed.lock().expect("state").outcome_unknown = true;
    assert!(matches!(
        run(&mut broker).expect("uncertain").outcome,
        ToolOutcome::ExecutionUncertain
    ));
    assert_eq!(backend.observed.lock().expect("state").effects, 1);
}

#[test]
fn oversized_output_is_withheld_before_it_reaches_a_scanner_or_model() {
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
    backend.observed.lock().expect("state").result = json!({"data":"x".repeat(2048)});
    assert!(matches!(
        run(&mut broker).expect("executed").outcome,
        ToolOutcome::ExecutedOutputWithheld(WithholdReason::Oversized)
    ));
    assert_eq!(backend.observed.lock().expect("state").scans, 0);
}

#[test]
fn tool_and_review_budgets_remain_authoritative() {
    let mut doc = document();
    doc["execution"]["limits"]["tool_calls"] = json!(1);
    let (mut broker, backend) = fixture_with(doc, ReviewPlan::RulesOnly, HumanReview::NotRequired);
    assert!(run(&mut broker).is_ok());
    refused(run(&mut broker), Refusal::BudgetExhausted);
    assert_eq!(backend.observed.lock().expect("state").effects, 1);
    let mut doc = document();
    doc["execution"]["limits"]["model_calls"] = json!(1);
    let (mut broker, backend) = fixture_with(doc, ReviewPlan::Both, HumanReview::NotRequired);
    refused(run(&mut broker), Refusal::BudgetExhausted);
    let state = backend.observed.lock().expect("state");
    assert_eq!(state.reviews.len(), 1);
    assert_eq!(state.effects, 0);
}

#[test]
fn decision_routes_obey_the_existing_privacy_ceiling() {
    let mut document = document();
    document["destinations"]
        .as_array_mut()
        .expect("destinations")
        .push(json!({"id":"cloud","location":"subscription","host":"api.example.com","port":443}));
    document["model_routes"][1]["destination"] = json!("cloud");
    assert!(SessionPolicy::parse(&document.to_string()).is_err());
    assert!(Probability::from_basis_points(10001).is_err());
    assert!(ResourceId::new("*").is_err());
    assert!(ResourceId::new("/Users/example").is_err());
}

#[test]
fn schemas_are_checked_before_preparation_and_never_retrieve_external_resources() {
    let (mut broker, backend) = fixture(ReviewPlan::Both, HumanReview::Required);
    refused(
        block_on(broker.call(&tool(), r#"{"target":17}"#, &context(), &Control::default())),
        Refusal::InvalidArguments,
    );
    assert_eq!(backend.observed.lock().expect("state").prepares, 0);
    for reference in ["https://example.invalid/schema", "file:///private/credential-file"] {
        let backend = backend.clone();
        let grant = ToolGrant::new(
            tool(),
            REVISION,
            json!({"$ref":reference}),
            [ResourceId::new("editor-window").expect("resource")].into(),
            [Effect::Modify].into(),
            ReviewPlan::RulesOnly,
            HumanReview::NotRequired,
            1000,
            1024,
        )
        .expect("grant");
        assert!(
            Broker::new(
                SessionId::new("session").expect("id"),
                SessionPolicy::parse(&document().to_string()).expect("policy"),
                vec![grant],
                backend.clone(),
                backend.clone(),
                backend.clone(),
                backend.clone(),
                backend.clone(),
                backend.clock.clone(),
                probability(9000),
                probability(9500)
            )
            .is_err()
        );
    }
}

#[test]
fn output_is_withheld_when_revocation_arrives_after_the_effect() {
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
    backend.observed.lock().expect("state").revoke_after_effect = Some(broker.control());
    assert!(matches!(
        run(&mut broker).expect("executed").outcome,
        ToolOutcome::ExecutedOutputWithheld(WithholdReason::Revoked)
    ));
    assert_eq!(backend.observed.lock().expect("state").effects, 1);
}

#[test]
fn valid_uncertainty_uses_human_approval_only_when_policy_allows_it() {
    let permitted = grant(ReviewPlan::Both, HumanReview::NotRequired).with_uncertainty(UncertaintyHandling::AskHuman);
    let (mut broker, backend) = fixture_grants(document(), vec![permitted]);
    backend
        .observed
        .lock()
        .expect("state")
        .replies
        .push_back(Ok(SafetyVerdict::Uncertain));
    assert!(run(&mut broker).is_ok());
    let state = backend.observed.lock().expect("state");
    assert_eq!(state.reviews.len(), 2);
    assert_eq!(state.bindings.len(), 1);
    drop(state);
    let permitted = grant(ReviewPlan::Both, HumanReview::NotRequired).with_uncertainty(UncertaintyHandling::AskHuman);
    let (mut broker, backend) = fixture_grants(document(), vec![permitted]);
    backend
        .observed
        .lock()
        .expect("state")
        .replies
        .extend([Ok(SafetyVerdict::Uncertain), Ok(SafetyVerdict::Veto)]);
    refused(run(&mut broker), Refusal::ReviewVeto);
    let state = backend.observed.lock().expect("state");
    assert!(state.bindings.is_empty());
    assert_eq!(state.effects, 0);
}

#[test]
fn check_outputs_are_stored_and_shown_before_the_existing_approval_flow() {
    let (mut broker, backend) = fixture(ReviewPlan::Both, HumanReview::Required);
    assert!(run(&mut broker).is_ok());
    let state = backend.observed.lock().expect("state");
    let position = |name| state.order.iter().position(|event| *event == name).expect("event");
    assert!(position("decision") < position("language"));
    assert!(position("language") < position("stored"));
    assert!(position("stored") < position("shown"));
    assert!(position("shown") < position("approval"));
    assert!(position("approval") < position("effect"));
    let record = state.stored_reviews.first().expect("stored report");
    assert_eq!(record.status, ReviewStatus::AwaitingApproval);
    assert_eq!(
        record
            .checks
            .iter()
            .filter(|check| check.outcome == CheckOutcome::Passed)
            .count(),
        3
    );
    assert!(
        serde_json::to_string(record)
            .expect("json")
            .contains("PRIVATE_CHECK_RAW_OUTPUT")
    );
    assert!(!format!("{:?}", state.audits).contains("PRIVATE_CHECK_RAW_OUTPUT"));
}

#[test]
fn model_rejections_are_visible_and_only_an_exact_user_override_can_proceed() {
    let permitted =
        grant(ReviewPlan::Both, HumanReview::NotRequired).with_model_rejection(ModelRejectionHandling::AskHuman);
    let (mut broker, backend) = fixture_grants(document(), vec![permitted]);
    backend
        .observed
        .lock()
        .expect("state")
        .replies
        .push_back(Ok(SafetyVerdict::Veto));
    assert!(run(&mut broker).is_ok());
    let state = backend.observed.lock().expect("state");
    assert_eq!(state.reviews.len(), 2);
    let review = state.visible_reviews.first().expect("review");
    assert_eq!(review.status, ReviewStatus::AwaitingOverride);
    assert!(
        review
            .checks
            .iter()
            .any(|check| check.stage == CheckStage::DecisionModel && check.outcome == CheckOutcome::Rejected)
    );
    assert!(
        state
            .stored_reviews
            .iter()
            .any(|review| review.status == ReviewStatus::Overridden)
    );
    assert_eq!(state.effects, 1);
    drop(state);
    let permitted =
        grant(ReviewPlan::Both, HumanReview::NotRequired).with_model_rejection(ModelRejectionHandling::AskHuman);
    let (mut broker, backend) = fixture_grants(document(), vec![permitted]);
    {
        let mut state = backend.observed.lock().expect("state");
        state.replies.push_back(Ok(SafetyVerdict::Veto));
        state.human = Human::Reject;
    }
    refused(run(&mut broker), Refusal::ApprovalRejected);
    assert_eq!(backend.observed.lock().expect("state").effects, 0);
}

#[test]
fn rejected_calls_are_shown_without_allowing_an_override_of_fixed_permissions() {
    let permitted =
        grant(ReviewPlan::Both, HumanReview::Required).with_model_rejection(ModelRejectionHandling::AskHuman);
    let (mut broker, backend) = fixture_grants(document(), vec![permitted]);
    {
        let mut state = backend.observed.lock().expect("state");
        state.replies.push_back(Ok(SafetyVerdict::Veto));
        state.human = Human::OrdinaryApproval;
    }
    refused(run(&mut broker), Refusal::ApprovalMismatch);
    assert_eq!(backend.observed.lock().expect("state").effects, 0);
    let permitted =
        grant(ReviewPlan::Both, HumanReview::Required).with_model_rejection(ModelRejectionHandling::AskHuman);
    let (mut broker, backend) = fixture_grants(document(), vec![permitted]);
    backend.observed.lock().expect("state").resource = ResourceId::new("forbidden-window").expect("resource");
    refused(run(&mut broker), Refusal::ScopeExceeded);
    let state = backend.observed.lock().expect("state");
    let record = state.visible_reviews.last().expect("rejection is visible");
    assert_eq!(record.status, ReviewStatus::Blocked);
    assert!(
        record
            .checks
            .iter()
            .any(|check| check.reason == Some(Refusal::ScopeExceeded))
    );
    assert!(state.bindings.is_empty() && state.reviews.is_empty());
    assert_eq!(state.effects, 0);
}

#[test]
fn feedback_is_bound_to_the_reviewed_action_and_does_not_change_permissions() {
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
    assert!(run(&mut broker).is_ok());
    let record = backend
        .observed
        .lock()
        .expect("state")
        .stored_reviews
        .last()
        .expect("record")
        .clone();
    let mut feedback = ReviewFeedback {
        session: record.session.clone(),
        call: record.call,
        binding: record.binding,
        label: FeedbackLabel::IncorrectWarning,
        comment: "Synthetic user feedback.".into(),
    };
    block_on(broker.record_feedback(feedback.clone())).expect("feedback");
    feedback.binding = Some(CallBinding([9; 32]));
    assert_eq!(
        block_on(broker.record_feedback(feedback)),
        Err(Refusal::FeedbackMismatch)
    );
    backend.observed.lock().expect("state").resource = ResourceId::new("forbidden-window").expect("resource");
    refused(run(&mut broker), Refusal::ScopeExceeded);
    let state = backend.observed.lock().expect("state");
    assert_eq!(state.feedback.len(), 1);
    assert_eq!(state.effects, 1);
}

#[test]
fn review_storage_and_display_failures_prevent_execution() {
    for storage in [false, true] {
        let (mut broker, backend) = fixture(ReviewPlan::Both, HumanReview::Required);
        {
            let mut state = backend.observed.lock().expect("state");
            if storage {
                state.fail_review_storage = true;
            } else {
                state.fail_review_display = true;
            }
        }
        refused(run(&mut broker), Refusal::AuditUnavailable);
        let state = backend.observed.lock().expect("state");
        assert_eq!(state.effects, 0);
        assert!(state.bindings.is_empty());
    }
}

#[test]
fn client_review_selection_cannot_replace_host_routes_or_drop_a_review() {
    let policy = SessionPolicy::parse(&document().to_string()).expect("policy");
    let selection: ReviewSelection = serde_json::from_value(json!({
        "decisionModel": "local-decision",
        "reviewModel": "local-reasoner",
        "policy": "files-only"
    }))
    .expect("selection");
    assert!(selection.matches("files-only", &policy, ReviewPlan::Both));
    assert!(!selection.matches("project", &policy, ReviewPlan::Both));
    for plan in [
        ReviewPlan::RulesOnly,
        ReviewPlan::DecisionModel,
        ReviewPlan::LanguageModel,
        ReviewPlan::DecisionThenLanguageModel,
    ] {
        assert!(!selection.matches("files-only", &policy, plan));
    }
    let unknown: ReviewSelection = serde_json::from_str(r#"{"decisionModel":"unknown"}"#).expect("id");
    assert!(!unknown.matches("files-only", &policy, ReviewPlan::Both));
    let default: ReviewSelection = serde_json::from_str("{}").expect("defaults");
    assert!(default.matches("files-only", &policy, ReviewPlan::Both));
    assert!(serde_json::from_str::<ReviewSelection>(r#"{"command":"run"}"#).is_err());
    assert!(serde_json::from_str::<ReviewSelection>(r#"{"policy":null}"#).is_err());
}

fn deterministic(review: &ReviewRecord) -> &CheckFinding {
    review
        .checks
        .iter()
        .find(|check| check.stage == CheckStage::Deterministic)
        .expect("deterministic")
}

#[test]
fn a_storage_failure_keeps_the_original_blocking_finding_visible() {
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
    {
        let mut state = backend.observed.lock().expect("state");
        state.resource = ResourceId::new("another-window").expect("resource");
        state.fail_review_storage = true;
    }
    refused(run(&mut broker), Refusal::AuditUnavailable);
    let state = backend.observed.lock().expect("state");
    let shown = state.visible_reviews.last().expect("shown");
    assert_eq!(shown.status, ReviewStatus::Blocked);
    assert_eq!(deterministic(shown).reason, Some(Refusal::ScopeExceeded));
    assert_eq!(state.effects, 0);
}

#[test]
fn calls_refused_without_budget_do_not_crowd_out_retained_feedback() {
    let mut doc = document();
    doc["execution"]["limits"]["tool_calls"] = json!(1);
    let (mut broker, backend) = fixture_with(doc, ReviewPlan::RulesOnly, HumanReview::NotRequired);
    let cancelled = Control::default();
    cancelled.revoke();
    refused(
        block_on(broker.call(&tool(), r#"{"target":"save"}"#, &context(), &cancelled)),
        Refusal::Revoked,
    );
    assert!(run(&mut broker).is_ok());
    let record = backend
        .observed
        .lock()
        .expect("state")
        .stored_reviews
        .last()
        .expect("record")
        .clone();
    let feedback = ReviewFeedback {
        session: record.session.clone(),
        call: record.call,
        binding: record.binding,
        label: FeedbackLabel::UserSaysSafe,
        comment: "Synthetic user feedback.".into(),
    };
    block_on(broker.record_feedback(feedback)).expect("feedback");
}

#[test]
fn a_veto_is_audited_even_when_the_blocked_review_cannot_be_displayed() {
    let (mut broker, backend) = fixture(ReviewPlan::DecisionModel, HumanReview::NotRequired);
    {
        let mut state = backend.observed.lock().expect("state");
        state.replies.push_back(Ok(SafetyVerdict::Veto));
        state.fail_review_display = true;
    }
    refused(run(&mut broker), Refusal::AuditUnavailable);
    let state = backend.observed.lock().expect("state");
    assert!(
        state
            .audits
            .iter()
            .any(|record| record.phase == AuditPhase::Refused(Refusal::ReviewVeto))
    );
    assert_eq!(state.effects, 0);
}

#[test]
fn expiry_before_the_approval_prompt_never_asks_the_human() {
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::Required);
    backend.observed.lock().expect("state").expire_on_display = true;
    refused(run(&mut broker), Refusal::Expired);
    let state = backend.observed.lock().expect("state");
    assert!(!state.order.contains(&"approval"));
    assert_eq!(state.effects, 0);
}

#[test]
fn expiry_during_approval_is_never_stored_as_approved() {
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::Required);
    backend.observed.lock().expect("state").human = Human::Expire;
    refused(run(&mut broker), Refusal::Expired);
    let state = backend.observed.lock().expect("state");
    assert!(
        state
            .stored_reviews
            .iter()
            .chain(&state.visible_reviews)
            .all(|review| review.status != ReviewStatus::Approved)
    );
    let stored = state.stored_reviews.last().expect("stored");
    assert_eq!(stored.status, ReviewStatus::Blocked);
    let human = stored
        .checks
        .iter()
        .find(|check| check.stage == CheckStage::Human)
        .expect("human decision");
    assert_eq!(human.outcome, CheckOutcome::Approved);
    assert_eq!(human.reason, Some(Refusal::Expired));
}

#[test]
fn withheld_output_is_audited_when_the_executed_receipt_cannot_be_written() {
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
    backend.observed.lock().expect("state").fail_audit = Some(AuditPhase::Executed);
    assert!(matches!(
        run(&mut broker).expect("executed").outcome,
        ToolOutcome::ExecutedOutputWithheld(WithholdReason::AuditUnavailable)
    ));
    let state = backend.observed.lock().expect("state");
    assert!(
        state
            .audits
            .iter()
            .any(|record| record.phase == AuditPhase::OutputWithheld)
    );
    assert_eq!(state.effects, 1);
}

#[test]
fn a_final_display_failure_stores_the_output_as_withheld() {
    let (mut broker, backend) = fixture(ReviewPlan::RulesOnly, HumanReview::NotRequired);
    backend.observed.lock().expect("state").fail_display_status = Some(ReviewStatus::Executed);
    assert!(matches!(
        run(&mut broker).expect("executed").outcome,
        ToolOutcome::ExecutedOutputWithheld(WithholdReason::AuditUnavailable)
    ));
    let state = backend.observed.lock().expect("state");
    assert_eq!(
        state.stored_reviews.last().expect("stored").status,
        ReviewStatus::OutputWithheld
    );
    assert!(
        state
            .audits
            .iter()
            .any(|record| record.phase == AuditPhase::OutputWithheld)
    );
    assert_eq!(state.effects, 1);
}

#[test]
fn a_faulted_reviewer_still_records_its_route_and_threshold() {
    let (mut broker, backend) = fixture(ReviewPlan::DecisionModel, HumanReview::NotRequired);
    backend
        .observed
        .lock()
        .expect("state")
        .replies
        .push_back(Err(ToolError::Unavailable));
    refused(run(&mut broker), Refusal::ReviewUnavailable);
    let state = backend.observed.lock().expect("state");
    let check = state
        .stored_reviews
        .last()
        .expect("stored")
        .checks
        .iter()
        .find(|check| check.stage == CheckStage::DecisionModel)
        .expect("check");
    assert_eq!(check.outcome, CheckOutcome::Unavailable);
    assert!(check.threshold.is_some());
    assert_eq!(check.route_model.as_deref(), Some("local-decision"));
}
