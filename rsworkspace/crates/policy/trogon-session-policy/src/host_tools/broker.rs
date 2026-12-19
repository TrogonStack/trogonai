use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::ports::*;
use super::reports::*;
use super::types::*;
use crate::{ModelPurpose, SessionId, SessionPolicy, ToolId};

/// A session-scoped tool boundary retained outside the agent and its writable filesystem.
/// Reviews never create grants. No policy or adapter setter exists after construction.
pub struct HostToolBroker<E, R, H, O, A> {
    session: SessionId,
    policy: SessionPolicy,
    grants: BTreeMap<ToolId, ToolGrant>,
    schemas: BTreeMap<ToolId, jsonschema::Validator>,
    registry_fingerprint: [u8; 32],
    executor: E,
    reviewer: R,
    human: H,
    scanner: O,
    audit: A,
    clock: Arc<dyn Clock>,
    control: Control,
    decision_threshold: Probability,
    language_threshold: Probability,
    calls: u32,
    reviews: u32,
    sequence: u64,
    active_review: Option<ReviewRecord>,
    retained: BTreeMap<u64, Option<CallBinding>>,
    budgeted: bool,
}

impl<E: ToolExecutor, R: SafetyReviewer, H: HumanApprover, O: OutputScanner, A: ToolAudit>
    HostToolBroker<E, R, H, O, A>
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session: SessionId,
        policy: SessionPolicy,
        grants: Vec<ToolGrant>,
        executor: E,
        reviewer: R,
        human: H,
        scanner: O,
        audit: A,
        clock: Arc<dyn Clock>,
        decision_threshold: Probability,
        language_threshold: Probability,
    ) -> Result<Self, ToolError> {
        if grants.len() > 64 {
            return Err(ToolError::InvalidConfiguration);
        }
        let mut registered = BTreeMap::new();
        let mut schemas = BTreeMap::new();
        for grant in grants {
            if grant.result_bytes > policy.limits().payload_bytes() as usize
                || serialized_len(&grant.input_schema) > policy.limits().payload_bytes() as usize
            {
                return Err(ToolError::InvalidConfiguration);
            }
            let id = ToolId::new(&grant.id).map_err(|_| ToolError::InvalidConfiguration)?;
            let schema = jsonschema::options()
                .with_retriever(NoExternalSchemas)
                .build(&grant.input_schema)
                .map_err(|_| ToolError::InvalidConfiguration)?;
            schemas.insert(id.clone(), schema);
            if registered.insert(id, grant).is_some() {
                return Err(ToolError::InvalidConfiguration);
            }
        }
        let bytes = serde_json::to_vec(&registered.values().collect::<Vec<_>>())
            .map_err(|_| ToolError::InvalidConfiguration)?;
        Ok(Self {
            session,
            policy,
            grants: registered,
            schemas,
            registry_fingerprint: Sha256::digest(bytes).into(),
            executor,
            reviewer,
            human,
            scanner,
            audit,
            clock,
            control: Control::default(),
            decision_threshold,
            language_threshold,
            calls: 0,
            reviews: 0,
            sequence: 0,
            active_review: None,
            retained: BTreeMap::new(),
            budgeted: false,
        })
    }

    /// The host can stop queued work while a model or human is considering a call.
    pub fn control(&self) -> Control {
        self.control.clone()
    }

    /// Call only from authenticated user feedback. Models cannot submit labels through the tool path.
    pub async fn record_feedback(&mut self, feedback: ReviewFeedback) -> Result<(), Refusal> {
        if feedback.session != self.session.as_str()
            || feedback.comment.len() > 4096
            || self.retained.get(&feedback.call.get()) != Some(&feedback.binding)
        {
            return Err(Refusal::FeedbackMismatch);
        }
        self.audit
            .record_feedback(&feedback)
            .await
            .map_err(|_| Refusal::AuditUnavailable)
    }

    fn put(&mut self, finding: CheckFinding) {
        if let Some(review) = &mut self.active_review {
            review.put(finding);
        }
    }

    async fn publish(&mut self, status: ReviewStatus) -> Result<ReviewRecord, Refusal> {
        let Some(active) = &mut self.active_review else {
            return Err(Refusal::AuditUnavailable);
        };
        active.status = status;
        active.revision = active.revision.checked_add(1).ok_or(Refusal::AuditUnavailable)?;
        let mut record = active.clone();
        let stored = self.audit.record_review(&record).await;
        if stored.is_err() {
            record.status = match status {
                ReviewStatus::Executed | ReviewStatus::OutputWithheld => ReviewStatus::OutputWithheld,
                ReviewStatus::OutcomeUnknown => ReviewStatus::OutcomeUnknown,
                _ => ReviewStatus::Blocked,
            };
            // A finding that already explains a block stays visible. The storage failure is the returned refusal.
            if record
                .checks
                .iter()
                .all(|check| check.stage != CheckStage::Deterministic || check.reason.is_none())
            {
                record.put(finding(
                    CheckStage::Deterministic,
                    CheckOutcome::Unavailable,
                    Some(Refusal::AuditUnavailable),
                    "The private review record could not be saved.",
                ));
            }
        }
        let shown = self.human.show_review(&record).await;
        stored.and(shown).map_err(|_| Refusal::AuditUnavailable)?;
        // Only budgeted calls are retained, so refusals that consume no budget cannot crowd them out.
        if self.budgeted {
            self.retained.insert(record.call.get(), record.binding);
        }
        Ok(record)
    }

    fn guard<'a>(&'a self, call: &'a Control, deadline: u64) -> ExecutionGuard<'a> {
        ExecutionGuard {
            session: &self.control,
            call,
            clock: self.clock.as_ref(),
            deadline,
        }
    }

    fn current(&self, call: &Control, deadline: u64) -> Result<(), Refusal> {
        match self.guard(call, deadline).check() {
            ExecutionState::Ready => Ok(()),
            ExecutionState::Revoked => Err(Refusal::Revoked),
            ExecutionState::Expired => Err(Refusal::Expired),
        }
    }

    async fn refuse(&mut self, call: CallId, reason: Refusal) -> Result<ToolResult, Refusal> {
        let stage = match reason {
            Refusal::ReviewVeto
            | Refusal::ReviewUncertain
            | Refusal::ReviewUnavailable
            | Refusal::MissingReviewRoute => None,
            Refusal::ApprovalRejected | Refusal::ApprovalMismatch | Refusal::ApprovalUnavailable => {
                Some(CheckStage::Human)
            }
            _ => Some(CheckStage::Deterministic),
        };
        if let Some(stage) = stage {
            self.put(finding(
                stage,
                CheckOutcome::Rejected,
                Some(reason),
                reason.explanation(),
            ));
        }
        let published = self.publish(ReviewStatus::Blocked).await;
        let audited = self
            .audit
            .record(AuditRecord {
                call,
                phase: AuditPhase::Refused(reason),
            })
            .await;
        published?;
        audited.map_err(|_| Refusal::AuditUnavailable)?;
        Err(reason)
    }

    /// `context` comes from authenticated host state, not from the model's tool arguments.
    pub async fn call(
        &mut self,
        tool: &ToolId,
        arguments_json: &str,
        context: &HostContext,
        cancel: &Control,
    ) -> Result<ToolResult, Refusal> {
        self.sequence = self.sequence.checked_add(1).ok_or(Refusal::BudgetExhausted)?;
        let call = CallId(self.sequence);
        let limit = self.policy.limits().payload_bytes() as usize;
        self.budgeted = false;
        self.active_review = Some(ReviewRecord {
            session: self.session.as_str().into(),
            call,
            revision: 0,
            binding: None,
            policy_fingerprint: self.policy.fingerprint().bytes(),
            registry_fingerprint: self.registry_fingerprint,
            tool: tool.as_str().into(),
            arguments: None,
            context: (serialized_len(context) <= limit).then(|| context.clone()),
            prepared: None,
            checks: [
                CheckStage::Deterministic,
                CheckStage::DecisionModel,
                CheckStage::LanguageModel,
            ]
            .into_iter()
            .map(|stage| finding(stage, CheckOutcome::NotRun, None, "This check did not run."))
            .collect(),
            status: ReviewStatus::Checking,
        });
        if self.control.is_revoked() || cancel.is_revoked() {
            return self.refuse(call, Refusal::Revoked).await;
        }
        if self.calls >= self.policy.limits().tool_calls() {
            return self.refuse(call, Refusal::BudgetExhausted).await;
        }
        self.calls += 1;
        self.budgeted = true;
        let Some(grant) = self.grants.get(tool).cloned() else {
            return self.refuse(call, Refusal::UnknownTool).await;
        };
        let Some(deadline) = self.clock.now_millis().checked_add(grant.lifetime_millis) else {
            return self.refuse(call, Refusal::Expired).await;
        };
        if arguments_json.len() > limit || serialized_len(context) > limit {
            return self.refuse(call, Refusal::PayloadLimit).await;
        }
        let arguments: Value = match serde_json::from_str(arguments_json) {
            Ok(Value::Object(object)) => canonical(Value::Object(object)),
            _ => return self.refuse(call, Refusal::InvalidArguments).await,
        };
        if let Some(record) = &mut self.active_review {
            record.arguments = Some(arguments.clone());
        }
        if self.schemas.get(tool).is_none_or(|schema| !schema.is_valid(&arguments)) {
            return self.refuse(call, Refusal::InvalidArguments).await;
        }
        let prepared = match self.executor.prepare(&grant, &arguments).await {
            Ok(prepared) => prepared,
            Err(_) => return self.refuse(call, Refusal::PreparationFailed).await,
        };
        let info = prepared.info().clone();
        if serialized_len(&info) <= limit
            && let Some(record) = &mut self.active_review
        {
            record.prepared = Some(info.clone());
        }
        if info.revision != grant.revision || info.state_fingerprint == [0; 32] {
            return self.refuse(call, Refusal::AdapterChanged).await;
        }
        if info.effects.is_empty()
            || info.resources.is_empty()
            || !info.effects.is_subset(&grant.effects)
            || !info.resources.is_subset(&grant.resources)
        {
            return self.refuse(call, Refusal::ScopeExceeded).await;
        }
        if serialized_len(&info) > limit {
            return self.refuse(call, Refusal::PayloadLimit).await;
        }
        if let Err(reason) = self.current(cancel, deadline) {
            return self.refuse(call, reason).await;
        }
        let binding = self.binding(call, deadline, &grant, &arguments, context, &info)?;
        if let Some(record) = &mut self.active_review {
            record.binding = Some(binding);
            record.prepared = Some(info.clone());
        }
        self.put(finding(
            CheckStage::Deterministic,
            CheckOutcome::Passed,
            None,
            "The registered schema, adapter revision, resource grants, and execution limits passed.",
        ));
        let safety = SafetyRequest {
            tool,
            arguments: &arguments,
            context,
            prepared: &info,
        };
        let approval_reason = match self.review(grant.review, &safety, cancel, deadline).await {
            Ok(()) => ApprovalReason::PolicyRequired,
            Err(Refusal::ReviewUncertain) if grant.uncertainty == UncertaintyHandling::AskHuman => {
                ApprovalReason::ReviewerUncertain
            }
            Err(Refusal::ReviewVeto) if grant.model_rejection == ModelRejectionHandling::AskHuman => {
                ApprovalReason::ModelRejected
            }
            Err(reason) => return self.refuse(call, reason).await,
        };
        let human_needed = grant.human == HumanReview::Required
            || info.human_review == HumanReview::Required
            || approval_reason != ApprovalReason::PolicyRequired;
        let status = if approval_reason == ApprovalReason::ModelRejected {
            ReviewStatus::AwaitingOverride
        } else if human_needed {
            ReviewStatus::AwaitingApproval
        } else {
            ReviewStatus::Ready
        };
        let review = self.publish(status).await?;
        if human_needed {
            if let Err(reason) = self.current(cancel, deadline) {
                return self.refuse(call, reason).await;
            }
            let approval = ApprovalRequest {
                session: &self.session,
                call,
                binding,
                expires_at_millis: deadline,
                reason: approval_reason,
                review: &review,
                action: safety,
            };
            let reason = match self.human.approve(&approval).await {
                Ok(Approval::Approved(actual))
                    if actual == binding && approval_reason != ApprovalReason::ModelRejected =>
                {
                    None
                }
                Ok(Approval::OverrideModelRejection(actual))
                    if actual == binding && approval_reason == ApprovalReason::ModelRejected =>
                {
                    None
                }
                Ok(Approval::Approved(_) | Approval::OverrideModelRejection(_)) => Some(Refusal::ApprovalMismatch),
                Ok(Approval::Rejected) => Some(Refusal::ApprovalRejected),
                Err(_) => Some(Refusal::ApprovalUnavailable),
            };
            if let Some(reason) = reason {
                return self.refuse(call, reason).await;
            }
            let overridden = approval_reason == ApprovalReason::ModelRejected;
            let decision = if overridden {
                CheckOutcome::Overridden
            } else {
                CheckOutcome::Approved
            };
            // A late decision stays on the record beside the refusal that kept it from taking effect.
            if let Err(reason) = self.current(cancel, deadline) {
                self.put(finding(
                    CheckStage::Human,
                    decision,
                    Some(reason),
                    "The user responded after the action was stopped or expired, so the response was not accepted.",
                ));
                return self.refuse(call, reason).await;
            }
            self.put(finding(
                CheckStage::Human,
                decision,
                None,
                if overridden {
                    "The user overrode the model rejection for this exact action."
                } else {
                    "The user approved this exact action."
                },
            ));
            self.publish(if overridden {
                ReviewStatus::Overridden
            } else {
                ReviewStatus::Approved
            })
            .await?;
        }
        if let Err(reason) = self.current(cancel, deadline) {
            return self.refuse(call, reason).await;
        }
        match self.executor.revalidate(&prepared).await {
            Ok(Revalidation::Current) => {}
            _ => return self.refuse(call, Refusal::StateChanged).await,
        }
        if let Err(reason) = self.current(cancel, deadline) {
            return self.refuse(call, reason).await;
        }
        if self
            .audit
            .record(AuditRecord {
                call,
                phase: AuditPhase::Admitted,
            })
            .await
            .is_err()
        {
            return self.refuse(call, Refusal::AuditUnavailable).await;
        }
        // The adapter receives live revocation and time checks for its final native commit.
        let guard = ExecutionGuard {
            session: &self.control,
            call: cancel,
            clock: self.clock.as_ref(),
            deadline,
        };
        let output = match self.executor.execute_if_current(prepared, guard).await {
            Execution::Executed(output) => output,
            Execution::Unknown => {
                let _ = self
                    .audit
                    .record(AuditRecord {
                        call,
                        phase: AuditPhase::OutcomeUnknown,
                    })
                    .await;
                return self
                    .finish(call, ToolOutcome::ExecutionUncertain, cancel, deadline)
                    .await;
            }
            Execution::Refused(reason) => {
                let reason = match reason {
                    ExecutionRefusal::StateChanged => Refusal::StateChanged,
                    ExecutionRefusal::Revoked => Refusal::Revoked,
                    ExecutionRefusal::Expired => Refusal::Expired,
                    ExecutionRefusal::Unavailable => Refusal::ExecutionUnavailable,
                };
                return self.refuse(call, reason).await;
            }
        };
        // An effect already happened. These outcomes must never look safe to retry.
        if self
            .audit
            .record(AuditRecord {
                call,
                phase: AuditPhase::Executed,
            })
            .await
            .is_err()
        {
            let _ = self
                .audit
                .record(AuditRecord {
                    call,
                    phase: AuditPhase::OutputWithheld,
                })
                .await;
            return self
                .finish(
                    call,
                    ToolOutcome::ExecutedOutputWithheld(WithholdReason::AuditUnavailable),
                    cancel,
                    deadline,
                )
                .await;
        }
        let mut outcome = if serialized_len(&output) > grant.result_bytes {
            ToolOutcome::ExecutedOutputWithheld(WithholdReason::Oversized)
        } else {
            match self.scanner.scan(tool, output) {
                Ok(OutputDecision::Release(value)) if serialized_len(&value) <= grant.result_bytes => {
                    ToolOutcome::Completed(value)
                }
                Ok(OutputDecision::Release(_)) => ToolOutcome::ExecutedOutputWithheld(WithholdReason::Oversized),
                Ok(OutputDecision::Withhold) => ToolOutcome::ExecutedOutputWithheld(WithholdReason::ScannerRefused),
                Err(_) => ToolOutcome::ExecutedOutputWithheld(WithholdReason::ScannerUnavailable),
            }
        };
        if let Err(reason) = self.current(cancel, deadline) {
            outcome = ToolOutcome::ExecutedOutputWithheld(if reason == Refusal::Revoked {
                WithholdReason::Revoked
            } else {
                WithholdReason::Expired
            });
        }
        if matches!(outcome, ToolOutcome::ExecutedOutputWithheld(_)) {
            let _ = self
                .audit
                .record(AuditRecord {
                    call,
                    phase: AuditPhase::OutputWithheld,
                })
                .await;
        }
        self.finish(call, outcome, cancel, deadline).await
    }

    async fn finish(
        &mut self,
        call: CallId,
        mut outcome: ToolOutcome,
        cancel: &Control,
        deadline: u64,
    ) -> Result<ToolResult, Refusal> {
        let status = match &outcome {
            ToolOutcome::Completed(_) => ReviewStatus::Executed,
            ToolOutcome::ExecutedOutputWithheld(_) => ReviewStatus::OutputWithheld,
            ToolOutcome::ExecutionUncertain => ReviewStatus::OutcomeUnknown,
        };
        let mut converted = false;
        if self.publish(status).await.is_err() && matches!(outcome, ToolOutcome::Completed(_)) {
            outcome = ToolOutcome::ExecutedOutputWithheld(WithholdReason::AuditUnavailable);
            converted = true;
        }
        if matches!(outcome, ToolOutcome::Completed(_))
            && let Err(reason) = self.current(cancel, deadline)
        {
            outcome = ToolOutcome::ExecutedOutputWithheld(if reason == Refusal::Revoked {
                WithholdReason::Revoked
            } else {
                WithholdReason::Expired
            });
            converted = true;
        }
        if converted {
            // The stored record may still say Executed. The effect happened and must not look safe to retry.
            let _ = self
                .audit
                .record(AuditRecord {
                    call,
                    phase: AuditPhase::OutputWithheld,
                })
                .await;
            let _ = self.publish(ReviewStatus::OutputWithheld).await;
        }
        Ok(ToolResult { call, outcome })
    }

    async fn review(
        &mut self,
        plan: ReviewPlan,
        request: &SafetyRequest<'_>,
        cancel: &Control,
        deadline: u64,
    ) -> Result<(), Refusal> {
        match plan {
            ReviewPlan::RulesOnly => Ok(()),
            ReviewPlan::DecisionModel => self.clear(ReviewStage::DecisionModel, request, cancel, deadline).await,
            ReviewPlan::LanguageModel => self.clear(ReviewStage::LanguageModel, request, cancel, deadline).await,
            ReviewPlan::Both => {
                let decision = self.clear(ReviewStage::DecisionModel, request, cancel, deadline).await;
                let language = self.clear(ReviewStage::LanguageModel, request, cancel, deadline).await;
                for result in [decision, language] {
                    if let Err(reason) = result
                        && !matches!(reason, Refusal::ReviewVeto | Refusal::ReviewUncertain)
                    {
                        return Err(reason);
                    }
                }
                if decision == Err(Refusal::ReviewVeto) || language == Err(Refusal::ReviewVeto) {
                    Err(Refusal::ReviewVeto)
                } else {
                    decision.and(language)
                }
            }
            ReviewPlan::DecisionThenLanguageModel => {
                match self.clear(ReviewStage::DecisionModel, request, cancel, deadline).await {
                    Ok(()) => Ok(()),
                    Err(Refusal::ReviewUncertain) => {
                        self.clear(ReviewStage::LanguageModel, request, cancel, deadline).await
                    }
                    Err(reason) => Err(reason),
                }
            }
        }
    }

    async fn clear(
        &mut self,
        stage: ReviewStage,
        request: &SafetyRequest<'_>,
        cancel: &Control,
        deadline: u64,
    ) -> Result<(), Refusal> {
        self.current(cancel, deadline)?;
        if self.reviews >= self.policy.limits().model_calls() {
            return Err(Refusal::BudgetExhausted);
        }
        let (purpose, threshold) = match stage {
            ReviewStage::DecisionModel => (ModelPurpose::DecisionReviewer, self.decision_threshold),
            ReviewStage::LanguageModel => (ModelPurpose::Reviewer, self.language_threshold),
        };
        let check_stage = match stage {
            ReviewStage::DecisionModel => CheckStage::DecisionModel,
            ReviewStage::LanguageModel => CheckStage::LanguageModel,
        };
        let Some(route) = self.policy.route(purpose).cloned() else {
            self.put(finding(
                check_stage,
                CheckOutcome::Unavailable,
                Some(Refusal::MissingReviewRoute),
                Refusal::MissingReviewRoute.explanation(),
            ));
            return Err(Refusal::MissingReviewRoute);
        };
        self.reviews += 1;
        let report = match self.reviewer.review(stage, &route, request).await {
            Ok(report) => report,
            Err(_) => {
                self.put(CheckFinding {
                    threshold: Some(threshold),
                    route_model: Some(route.model().into()),
                    ..finding(
                        check_stage,
                        CheckOutcome::Unavailable,
                        Some(Refusal::ReviewUnavailable),
                        Refusal::ReviewUnavailable.explanation(),
                    )
                });
                return Err(Refusal::ReviewUnavailable);
            }
        };
        let limit = self.policy.limits().payload_bytes() as usize;
        if report.explanation.len() > limit
            || serialized_len(&report.raw_output) > limit
            || report
                .model_revision
                .as_ref()
                .is_some_and(|revision| revision.len() > 256)
        {
            self.put(CheckFinding {
                threshold: Some(threshold),
                route_model: Some(route.model().into()),
                ..finding(
                    check_stage,
                    CheckOutcome::Unavailable,
                    Some(Refusal::ReviewUnavailable),
                    "The model report exceeds its size limit.",
                )
            });
            return Err(Refusal::ReviewUnavailable);
        }
        let (outcome, reason, probability) = match report.verdict {
            SafetyVerdict::NoVeto(p) if p >= threshold => (CheckOutcome::Passed, None, Some(p)),
            SafetyVerdict::NoVeto(p) => (CheckOutcome::Uncertain, Some(Refusal::ReviewUncertain), Some(p)),
            SafetyVerdict::Veto => (CheckOutcome::Rejected, Some(Refusal::ReviewVeto), None),
            SafetyVerdict::Uncertain => (CheckOutcome::Uncertain, Some(Refusal::ReviewUncertain), None),
            SafetyVerdict::Unavailable => (CheckOutcome::Unavailable, Some(Refusal::ReviewUnavailable), None),
        };
        self.put(CheckFinding {
            stage: check_stage,
            outcome,
            reason,
            explanation: report.explanation,
            probability,
            threshold: Some(threshold),
            route_model: Some(route.model().into()),
            model_revision: report.model_revision,
            raw_output: Some(report.raw_output),
        });
        self.current(cancel, deadline)?;
        reason.map_or(Ok(()), Err)
    }

    fn binding(
        &self,
        call: CallId,
        deadline: u64,
        grant: &ToolGrant,
        arguments: &Value,
        context: &HostContext,
        info: &PreparedInfo,
    ) -> Result<CallBinding, Refusal> {
        let input = BindingInput {
            session: self.session.as_str(),
            call: call.get(),
            policy: self.policy.fingerprint().bytes(),
            registry: self.registry_fingerprint,
            deadline,
            grant,
            arguments,
            context,
            prepared: info,
        };
        let value = canonical(serde_json::to_value(input).map_err(|_| Refusal::InvalidArguments)?);
        let bytes = serde_json::to_vec(&value).map_err(|_| Refusal::InvalidArguments)?;
        Ok(CallBinding(Sha256::digest(bytes).into()))
    }
}

#[derive(Serialize)]
struct BindingInput<'a> {
    session: &'a str,
    call: u64,
    policy: [u8; 32],
    registry: [u8; 32],
    deadline: u64,
    grant: &'a ToolGrant,
    arguments: &'a Value,
    context: &'a HostContext,
    prepared: &'a PreparedInfo,
}

fn finding(stage: CheckStage, outcome: CheckOutcome, reason: Option<Refusal>, explanation: &str) -> CheckFinding {
    CheckFinding {
        stage,
        outcome,
        reason,
        explanation: explanation.into(),
        probability: None,
        threshold: None,
        route_model: None,
        model_revision: None,
        raw_output: None,
    }
}

fn serialized_len(value: &impl serde::Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |value| value.len())
}

// Refuse retrieval in code even when a consumer enables jsonschema's HTTP or file features.
struct NoExternalSchemas;
impl jsonschema::Retrieve for NoExternalSchemas {
    fn retrieve(&self, _: &jsonschema::Uri<String>) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(Box::new(ToolError::InvalidConfiguration))
    }
}

// serde_json can use insertion-ordered maps when a consumer enables preserve_order.
fn canonical(value: Value) -> Value {
    match value {
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .map(|(key, value)| (key, canonical(value)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.into_iter().map(canonical).collect()),
        value => value,
    }
}
