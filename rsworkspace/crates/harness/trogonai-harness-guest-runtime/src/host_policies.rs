//! Guest-side bridges for host-selected policy components.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::{Either, select};
use trogonai_harness_agent::model_call_plugin::ModelCallPlugin;
use trogonai_harness_contracts::hook as native_hook;
#[cfg(test)]
use trogonai_harness_host::ContractChecker;
use trogonai_harness_host::Tracer;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::contract_checker::CheckerError;
use trogonai_harness_host::model_call_plugin::{
    AfterCall, BeforeCall, CallDecision, CallIndex, ExcerptRole, ModelCallConnector, ModelCallPluginError,
};
use trogonai_harness_tooling::hooks::{HookRuntime, HookRuntimeView};
use trogonai_harness_types::contract::{
    AcceptanceCheck, AttemptBudget, Baseline, CheckOutcome, CheckReport, ContractVerdict, PathChange, PathChangeKind,
    ProtectedPattern, TaskContract,
};
use trogonai_harness_types::{CheckId, ContentHash, ContractId, Disposition, TurnPresentationOutcome};

use crate::bindings;
use bindings::trogonstack::trogonai::{host_contracts, host_lifecycle_hooks, host_model_call};
use bindings::trogonstack::trogonai_contract::types as contract;
use bindings::trogonstack::trogonai_hook::types as hook;
use bindings::trogonstack::trogonai_model_call::types as model_call;

struct HostHook {
    handler: u32,
    name: native_hook::HandlerName,
}

impl HostHook {
    fn new(handler: u32, name: String) -> Result<Self, native_hook::InvalidHandlerNameError> {
        Ok(Self {
            handler,
            name: native_hook::HandlerName::new(name)?,
        })
    }
}

fn handler_error(error: hook::HandlerError) -> native_hook::HandlerError {
    match error {
        hook::HandlerError::Failed(message) => native_hook::HandlerError::Failed { message },
        hook::HandlerError::Cancelled => native_hook::HandlerError::Cancelled,
    }
}

fn invocation(input: native_hook::Invocation) -> Result<hook::Invocation, native_hook::HandlerError> {
    let failed = |message: &'static str| native_hook::HandlerError::Failed {
        message: message.to_owned(),
    };
    let kind = match input.scope.kind() {
        native_hook::ScopeKind::Interactive => hook::ScopeKind::Interactive,
        native_hook::ScopeKind::Ask => hook::ScopeKind::Ask,
        native_hook::ScopeKind::Acp => hook::ScopeKind::Acp,
        native_hook::ScopeKind::Subagent => hook::ScopeKind::Subagent(
            input
                .scope
                .ordinal()
                .ok_or_else(|| failed("component hooks require a numbered subagent scope"))?,
        ),
    };
    Ok(hook::Invocation {
        scope: hook::Scope {
            kind,
            workspace_root: input
                .scope
                .workspace_root()
                .to_str()
                .ok_or_else(|| failed("non-UTF8 hook workspace"))?
                .to_owned(),
            session: input.scope.session().map(ToString::to_string),
        },
        turn: input.turn.map(|turn| turn.get()),
    })
}

fn disposition(value: Disposition) -> hook::Disposition {
    match value {
        Disposition::Completed => hook::Disposition::Completed,
        Disposition::LengthLimited => hook::Disposition::LengthLimited,
        Disposition::Interrupted => hook::Disposition::Interrupted,
        Disposition::ProviderFailure => hook::Disposition::ProviderFailure,
        Disposition::InvalidCompletion => hook::Disposition::InvalidCompletion,
    }
}

fn presentation(value: TurnPresentationOutcome) -> hook::TurnPresentationOutcome {
    match value {
        TurnPresentationOutcome::Completed => hook::TurnPresentationOutcome::Completed,
        TurnPresentationOutcome::Interrupted => hook::TurnPresentationOutcome::Interrupted,
        TurnPresentationOutcome::Failed => hook::TurnPresentationOutcome::Failed,
        TurnPresentationOutcome::Paused => hook::TurnPresentationOutcome::Paused,
    }
}

impl native_hook::Hook for HostHook {
    fn name(&self) -> &native_hook::HandlerName {
        &self.name
    }
}

#[async_trait]
impl native_hook::PreToolUseHandler for HostHook {
    async fn run(
        &self,
        input: native_hook::PreToolUseInput,
    ) -> Result<native_hook::PreToolUseAction, native_hook::HandlerError> {
        let action = host_lifecycle_hooks::pre_tool_use(
            self.handler,
            hook::PreToolUseInput {
                invocation: invocation(input.invocation)?,
                step: input.step.get(),
                call_id: input.call_id.to_string(),
                tool: input.tool.to_string(),
                arguments_json: input.arguments_json,
            },
        )
        .await
        .map_err(handler_error)?;
        Ok(match action {
            hook::PreToolUseAction::Unchanged => native_hook::PreToolUseAction::Unchanged,
            hook::PreToolUseAction::Rewrite(arguments_json) => {
                native_hook::PreToolUseAction::Rewrite { arguments_json }
            }
            hook::PreToolUseAction::Block(reason) => native_hook::PreToolUseAction::Block { reason },
        })
    }
}

#[async_trait]
impl native_hook::StopHandler for HostHook {
    async fn run(&self, input: native_hook::StopInput) -> Result<native_hook::StopAction, native_hook::HandlerError> {
        let action = host_lifecycle_hooks::stop(
            self.handler,
            hook::StopInput {
                invocation: invocation(input.invocation)?,
                step: input.step.get(),
                assistant_text: input.assistant_text,
                provider_disposition: disposition(input.provider_disposition),
                can_continue: input.can_continue,
            },
        )
        .await
        .map_err(handler_error)?;
        Ok(match action {
            hook::StopAction::Allow => native_hook::StopAction::Allow,
            hook::StopAction::ContinueOnce(context) => native_hook::StopAction::ContinueOnce { context },
        })
    }
}

#[async_trait]
impl native_hook::PostTurnEndHandler for HostHook {
    async fn run(&self, input: native_hook::PostTurnEndInput) -> Result<(), native_hook::HandlerError> {
        host_lifecycle_hooks::post_turn_end(
            self.handler,
            hook::PostTurnEndInput {
                invocation: invocation(input.invocation)?,
                outcome: presentation(input.outcome),
                provider_disposition: input.provider_disposition.map(disposition),
            },
        )
        .await
        .map_err(handler_error)
    }
}

#[async_trait]
impl native_hook::AttentionRequiredHandler for HostHook {
    async fn run(&self, input: native_hook::AttentionRequiredInput) -> Result<(), native_hook::HandlerError> {
        host_lifecycle_hooks::attention_required(
            self.handler,
            hook::AttentionRequiredInput {
                invocation: invocation(input.invocation)?,
                kind: match input.kind {
                    native_hook::AttentionKind::Permission => hook::AttentionKind::Permission,
                    native_hook::AttentionKind::Question => hook::AttentionKind::Question,
                    native_hook::AttentionKind::RouteRecovery => hook::AttentionKind::RouteRecovery,
                },
            },
        )
        .await
        .map_err(handler_error)
    }
}

#[async_trait]
impl native_hook::TurnStartHandler for HostHook {
    async fn run(&self, input: native_hook::TurnStartInput) -> Result<(), native_hook::HandlerError> {
        host_lifecycle_hooks::turn_start(
            self.handler,
            hook::TurnStartInput {
                invocation: invocation(input.invocation)?,
            },
        )
        .await
        .map_err(handler_error)
    }
}

#[async_trait]
impl native_hook::SessionStartHandler for HostHook {
    async fn run(&self, input: native_hook::SessionStartInput) -> Result<(), native_hook::HandlerError> {
        host_lifecycle_hooks::session_start(
            self.handler,
            hook::SessionStartInput {
                invocation: invocation(input.invocation)?,
                resumable: input.resumable,
            },
        )
        .await
        .map_err(handler_error)
    }
}

#[async_trait]
impl native_hook::SessionEndHandler for HostHook {
    async fn run(&self, input: native_hook::SessionEndInput) -> Result<(), native_hook::HandlerError> {
        host_lifecycle_hooks::session_end(
            self.handler,
            hook::SessionEndInput {
                invocation: invocation(input.invocation)?,
            },
        )
        .await
        .map_err(handler_error)
    }
}

#[async_trait]
impl native_hook::PrepareRequestHandler for HostHook {
    async fn run(
        &self,
        input: native_hook::PrepareRequestInput,
    ) -> Result<native_hook::PrepareRequestAction, native_hook::HandlerError> {
        let action = host_lifecycle_hooks::prepare_request(
            self.handler,
            hook::PrepareRequestInput {
                invocation: invocation(input.invocation)?,
                model: input.model,
                system_prompt: input.system_prompt,
                turn_guidance: input.turn_guidance,
            },
        )
        .await
        .map_err(handler_error)?;
        Ok(match action {
            hook::PrepareRequestAction::Unchanged => native_hook::PrepareRequestAction::Unchanged,
            hook::PrepareRequestAction::Replace(instructions) => native_hook::PrepareRequestAction::Replace {
                system_prompt: instructions.system_prompt,
                turn_guidance: instructions.turn_guidance,
            },
        })
    }
}

/// Build the view from the host-selected registrations before accepting a turn.
pub async fn lifecycle_view(tracer: Arc<Tracer>) -> Result<HookRuntimeView, String> {
    let registrations = host_lifecycle_hooks::registrations().await;
    if registrations.len() > 64 {
        return Err("too many host lifecycle hooks".to_owned());
    }
    let mut runtime = HookRuntime::new(tracer);
    for (index, registration) in registrations.into_iter().enumerate() {
        let handler = u32::try_from(index).map_err(|_| "too many host lifecycle hooks".to_owned())?;
        let adapter = Arc::new(HostHook::new(handler, registration.name).map_err(|error| error.to_string())?);
        for event in registration.events {
            match event {
                hook::HookEvent::PreToolUse => runtime
                    .register_pre_tool_use(adapter.clone())
                    .map_err(|error| error.to_string())?,
                hook::HookEvent::Stop => runtime
                    .register_stop(adapter.clone())
                    .map_err(|error| error.to_string())?,
                hook::HookEvent::PostTurnEnd => runtime
                    .register_post_turn_end(adapter.clone())
                    .map_err(|error| error.to_string())?,
                hook::HookEvent::AttentionRequired => runtime
                    .register_attention_required(adapter.clone())
                    .map_err(|error| error.to_string())?,
                hook::HookEvent::TurnStart => runtime
                    .register_turn_start(adapter.clone())
                    .map_err(|error| error.to_string())?,
                hook::HookEvent::SessionStart => runtime
                    .register_session_start(adapter.clone())
                    .map_err(|error| error.to_string())?,
                hook::HookEvent::SessionEnd => runtime
                    .register_session_end(adapter.clone())
                    .map_err(|error| error.to_string())?,
                hook::HookEvent::PrepareRequest => runtime
                    .register_prepare_request(adapter.clone())
                    .map_err(|error| error.to_string())?,
            }
        }
    }
    Ok(runtime.freeze())
}

struct HostModelCallConnector;

fn native_call_index(input: CallIndex) -> model_call::CallIndex {
    model_call::CallIndex {
        turn: input.turn,
        step: input.step.get(),
        call: input.call,
        attempt: input.attempt,
    }
}

#[async_trait(?Send)]
impl ModelCallConnector for HostModelCallConnector {
    async fn before_call(&self, input: BeforeCall) -> Result<CallDecision, ModelCallPluginError> {
        let decision = host_model_call::before_call(model_call::BeforeCallInput {
            call: native_call_index(input.call),
            shape: model_call::ConversationShape {
                messages: input.shape.messages,
                user_messages: input.shape.user_messages,
                assistant_messages: input.shape.assistant_messages,
                tool_results: input.shape.tool_results,
                tool_calls: input.shape.tool_calls,
                text_bytes: input.shape.text_bytes,
            },
            excerpts: input
                .excerpts
                .into_iter()
                .map(|excerpt| model_call::Excerpt {
                    role: match excerpt.role {
                        ExcerptRole::User => model_call::ExcerptRole::User,
                        ExcerptRole::Assistant => model_call::ExcerptRole::Assistant,
                        ExcerptRole::ToolResult => model_call::ExcerptRole::ToolResult,
                    },
                    text: excerpt.text,
                })
                .collect(),
        })
        .await;
        match decision {
            model_call::CallDecision::Keep => Ok(CallDecision::Keep),
            model_call::CallDecision::Abort => Ok(CallDecision::Abort),
            model_call::CallDecision::Append(text) => Ok(CallDecision::Append(text)),
        }
    }

    async fn after_call(&self, input: AfterCall) -> Result<Option<String>, ModelCallPluginError> {
        Ok(host_model_call::after_call(model_call::AfterCallInput {
            call: native_call_index(input.call),
            model: input.model.into_string(),
            usage: model_call::Usage {
                input_tokens: input.usage.input_tokens,
                output_tokens: input.usage.output_tokens,
            },
            replaced: input.replaced,
            reply_tool_calls: input.reply_tool_calls,
        })
        .await)
    }
}

/// A host model-call policy receives only the request outline.
pub async fn model_call_hook() -> Option<Arc<dyn trogonai_harness_agent::model_call_hook::ModelCallHook>> {
    if !host_model_call::available().await {
        return None;
    }
    Some(ModelCallPlugin::new(Arc::new(HostModelCallConnector)).hook(None))
}

pub(crate) struct HostContractChecker;

fn contract_out(contract: &TaskContract) -> contract::Contract {
    contract::Contract {
        id: contract.id().to_string(),
        goal: contract.goal().to_owned(),
        checks: contract
            .checks()
            .iter()
            .map(|check| contract::AcceptanceCheck {
                id: check.id().to_string(),
                program: check.program().to_owned(),
                args: check.args().to_vec(),
                timeout_millis: u64::try_from(check.timeout().as_millis()).unwrap_or(u64::MAX),
            })
            .collect(),
        protected: contract
            .protected()
            .iter()
            .map(|pattern| pattern.as_str().to_owned())
            .collect(),
        max_attempts: contract.budget().get(),
    }
}

fn contract_in(input: contract::Contract) -> Result<TaskContract, CheckerError> {
    let failed = |message: String| CheckerError::Failed(message);
    let id = ContractId::new(input.id).map_err(|error| failed(error.to_string()))?;
    let checks = input
        .checks
        .into_iter()
        .map(|check| {
            let id = CheckId::new(check.id).map_err(|error| failed(error.to_string()))?;
            let mut command = Vec::with_capacity(check.args.len().saturating_add(1));
            command.push(check.program);
            command.extend(check.args);
            AcceptanceCheck::new(id, command, Duration::from_millis(check.timeout_millis))
                .map_err(|error| failed(error.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let protected = input
        .protected
        .into_iter()
        .map(|pattern| ProtectedPattern::new(pattern).map_err(|error| failed(error.to_string())))
        .collect::<Result<Vec<_>, _>>()?;
    let budget = AttemptBudget::new(input.max_attempts).map_err(|error| failed(error.to_string()))?;
    TaskContract::new(id, input.goal, checks, protected, budget).map_err(|error| failed(error.to_string()))
}

fn checker_error(input: contract::CheckerError) -> CheckerError {
    match input {
        contract::CheckerError::Failed(reason) => CheckerError::Failed(reason),
        contract::CheckerError::Unreadable(file) => CheckerError::Unreadable {
            path: file.path,
            reason: file.reason,
        },
        contract::CheckerError::Cancelled => CheckerError::Cancelled,
    }
}

fn baseline_out(input: contract::Baseline) -> Result<Baseline, CheckerError> {
    let files = input
        .files
        .into_iter()
        .map(|file| {
            let path = file.path;
            match ContentHash::parse(&file.sha256) {
                Some(hash) => Ok((path, hash)),
                None => Err(CheckerError::Failed(format!(
                    "the digest for `{path}` is not a SHA-256"
                ))),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Baseline::new(files))
}

fn baseline_in(input: Baseline) -> contract::Baseline {
    contract::Baseline {
        files: input
            .files()
            .map(|(path, hash)| contract::ProtectedFile {
                path: path.to_owned(),
                sha256: hash.to_string(),
            })
            .collect(),
    }
}

fn check_id(input: String) -> Result<CheckId, CheckerError> {
    CheckId::new(input).map_err(|error| CheckerError::Failed(error.to_string()))
}

fn verdict(input: contract::Verdict) -> Result<ContractVerdict, CheckerError> {
    Ok(match input {
        contract::Verdict::Met(passed) => ContractVerdict::Met {
            passed: passed.into_iter().map(check_id).collect::<Result<_, _>>()?,
        },
        contract::Verdict::Unmet(reports) => ContractVerdict::Unmet {
            reports: reports
                .into_iter()
                .map(|report| {
                    let outcome = match report.outcome {
                        contract::CheckOutcome::Passed => CheckOutcome::Passed,
                        contract::CheckOutcome::Failed(failed) => CheckOutcome::Failed {
                            code: failed.code,
                            tail: failed.tail,
                        },
                        contract::CheckOutcome::TimedOut(tail) => CheckOutcome::TimedOut { tail },
                        contract::CheckOutcome::Unavailable(reason) => CheckOutcome::Unavailable { reason },
                    };
                    Ok(CheckReport::new(check_id(report.id)?, outcome))
                })
                .collect::<Result<_, CheckerError>>()?,
        },
        contract::Verdict::Tampered(changes) => ContractVerdict::Tampered {
            changes: changes
                .into_iter()
                .map(|change| {
                    PathChange::new(
                        change.path,
                        match change.kind {
                            contract::PathChangeKind::Added => PathChangeKind::Added,
                            contract::PathChangeKind::Modified => PathChangeKind::Modified,
                            contract::PathChangeKind::Removed => PathChangeKind::Removed,
                        },
                    )
                })
                .collect(),
        },
    })
}

#[async_trait(?Send)]
impl trogonai_harness_host::ContractChecker for HostContractChecker {
    async fn baseline(&self, contract: &TaskContract) -> Result<Baseline, CheckerError> {
        host_contracts::take_baseline(contract_out(contract))
            .await
            .map_err(checker_error)
            .and_then(baseline_out)
    }

    async fn evaluate(
        &self,
        contract: &TaskContract,
        baseline: &Baseline,
        cancel: &CancelToken,
    ) -> Result<ContractVerdict, CheckerError> {
        let cancelled = cancel.cancelled();
        let evaluation = host_contracts::evaluate(contract_out(contract), baseline_in(baseline.clone()));
        futures_util::pin_mut!(cancelled, evaluation);
        match select(cancelled, evaluation).await {
            Either::Left(_) => Err(CheckerError::Cancelled),
            Either::Right((result, _)) => result.map_err(checker_error).and_then(verdict),
        }
    }
}

/// Return the host-selected contract and checker together. Malformed terms stop startup.
pub async fn bound_contract() -> Result<Option<(TaskContract, Arc<dyn trogonai_harness_host::ContractChecker>)>, String>
{
    let Some(terms) = host_contracts::active().await else {
        return Ok(None);
    };
    let contract = contract_in(terms).map_err(|error| error.to_string())?;
    Ok(Some((contract, Arc::new(HostContractChecker))))
}

#[test]
fn a_cancelled_turn_never_dispatches_the_host_contract_check() {
    let contract = TaskContract::from_json(
        r#"{"id":"check","goal":"Check the workspace","max_attempts":1,
            "checks":[{"id":"check","run":["check"],"timeout_secs":1}]}"#,
    )
    .unwrap();
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        futures_executor::block_on(HostContractChecker.evaluate(&contract, &Baseline::default(), &cancel)),
        Err(CheckerError::Cancelled)
    );
}

#[test]
fn contracts_keep_their_command_boundaries_and_reject_invalid_host_terms() {
    let contract = TaskContract::from_json(
        r#"{
        "id":"workspace", "goal":"Verify the workspace", "max_attempts":2,
        "checks":[{"id":"check","run":["check","two words","--strict"],"timeout_secs":7}],
        "protect":["tests/**"]
    }"#,
    )
    .unwrap();
    let mut terms = contract_out(&contract);
    assert_eq!(terms.checks[0].program, "check");
    assert_eq!(terms.checks[0].args, ["two words", "--strict"]);
    assert_eq!(terms.checks[0].timeout_millis, 7000);
    assert_eq!(contract_in(contract_out(&contract)).unwrap(), contract);
    terms.protected[0].clear();
    assert!(matches!(contract_in(terms), Err(CheckerError::Failed(_))));
    let mut terms = contract_out(&contract);
    terms.max_attempts = 0;
    assert!(matches!(contract_in(terms), Err(CheckerError::Failed(_))));
    let mut terms = contract_out(&contract);
    terms.checks[0].program.clear();
    assert!(matches!(contract_in(terms), Err(CheckerError::Failed(_))));
}

#[test]
fn the_guest_refuses_an_invalid_protected_digest_instead_of_dropping_the_file() {
    let baseline = Baseline::new([("tests/check".to_owned(), ContentHash::of(b"original"))]);
    let mut wire = baseline_in(baseline.clone());
    assert_eq!(baseline_out(baseline_in(baseline.clone())).unwrap(), baseline);
    wire.files[0].sha256.truncate(63);
    assert!(matches!(baseline_out(wire), Err(CheckerError::Failed(reason)) if reason.contains("tests/check")));
}

#[test]
fn a_checker_verdict_preserves_outcomes_and_rejects_invalid_check_ids() {
    assert!(verdict(contract::Verdict::Met(vec![String::new()])).is_err());
    assert_eq!(
        verdict(contract::Verdict::Met(vec!["check".to_owned()])).unwrap(),
        ContractVerdict::Met {
            passed: vec![CheckId::new("check").unwrap()]
        }
    );
    let outcomes = [
        (contract::CheckOutcome::Passed, CheckOutcome::Passed),
        (
            contract::CheckOutcome::Failed(contract::FailedCheck {
                code: Some(7),
                tail: "failure".into(),
            }),
            CheckOutcome::Failed {
                code: Some(7),
                tail: "failure".into(),
            },
        ),
        (
            contract::CheckOutcome::TimedOut("slow".into()),
            CheckOutcome::TimedOut { tail: "slow".into() },
        ),
        (
            contract::CheckOutcome::Unavailable("missing".into()),
            CheckOutcome::Unavailable {
                reason: "missing".into(),
            },
        ),
    ];
    let unnamed = contract::CheckReport {
        id: String::new(),
        outcome: contract::CheckOutcome::Passed,
    };
    assert!(verdict(contract::Verdict::Unmet(vec![unnamed])).is_err());
    let mut checks = Vec::new();
    let mut reports = Vec::new();
    for (index, (wire, outcome)) in outcomes.into_iter().enumerate() {
        let id = format!("check-{index}");
        reports.push(CheckReport::new(CheckId::new(id.clone()).unwrap(), outcome));
        checks.push(contract::CheckReport { id, outcome: wire });
    }
    assert_eq!(
        verdict(contract::Verdict::Unmet(checks)).unwrap(),
        ContractVerdict::Unmet { reports }
    );
    let paths = [
        ("a", contract::PathChangeKind::Added, PathChangeKind::Added),
        ("b", contract::PathChangeKind::Modified, PathChangeKind::Modified),
        ("c", contract::PathChangeKind::Removed, PathChangeKind::Removed),
    ];
    let mut edits = Vec::new();
    let mut changes = Vec::new();
    for (path, wire, kind) in paths {
        edits.push(contract::PathChange {
            path: path.into(),
            kind: wire,
        });
        changes.push(PathChange::new(path, kind));
    }
    assert_eq!(
        verdict(contract::Verdict::Tampered(edits)).unwrap(),
        ContractVerdict::Tampered { changes }
    );
}

#[test]
fn host_failures_keep_their_reason_and_cancellation_stays_distinct() {
    assert!(matches!(
        checker_error(contract::CheckerError::Cancelled),
        CheckerError::Cancelled
    ));
    assert!(
        matches!(checker_error(contract::CheckerError::Failed("stopped".into())),
        CheckerError::Failed(reason) if reason == "stopped")
    );
    let file = contract::UnreadableFile {
        path: "proof.txt".into(),
        reason: "denied".into(),
    };
    assert!(matches!(checker_error(contract::CheckerError::Unreadable(file)),
        CheckerError::Unreadable {path, reason} if path == "proof.txt" && reason == "denied"));
    assert!(matches!(
        handler_error(hook::HandlerError::Cancelled),
        native_hook::HandlerError::Cancelled
    ));
    assert!(matches!(handler_error(hook::HandlerError::Failed("refused".into())),
        native_hook::HandlerError::Failed {message} if message == "refused"));
}

#[test]
fn hook_invocations_keep_their_surface_and_require_a_numbered_child() {
    let hook = HostHook::new(2, "observer".into()).unwrap();
    assert_eq!(native_hook::Hook::name(&hook).as_str(), "observer");
    assert!(HostHook::new(1, String::new()).is_err());
    #[cfg(unix)]
    {
        let path = std::path::Path::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&[0xff]));
        let request = native_hook::Invocation::new(native_hook::Scope::ask(path));
        assert!(
            matches!(invocation(request), Err(native_hook::HandlerError::Failed { message }) if message.contains("non-UTF8"))
        );
    }
    let child = native_hook::Scope::subagent("root");
    assert!(invocation(native_hook::Invocation::new(child.clone())).is_err());
    let request = native_hook::Invocation::new(child.numbered(7)).in_turn(trogonai_harness_types::TurnId::new(6));
    let wire = invocation(request).unwrap();
    assert!(matches!(wire.scope.kind, hook::ScopeKind::Subagent(7)));
    assert_eq!(wire.scope.workspace_root, "root");
    assert_eq!(wire.turn, Some(6));
    let kind = |scope| invocation(native_hook::Invocation::new(scope)).unwrap().scope.kind;
    assert!(matches!(kind(native_hook::Scope::ask("root")), hook::ScopeKind::Ask));
    assert!(matches!(kind(native_hook::Scope::acp("root")), hook::ScopeKind::Acp));
    assert!(matches!(
        kind(native_hook::Scope::interactive("root")),
        hook::ScopeKind::Interactive
    ));
}

#[test]
fn lifecycle_observers_can_distinguish_provider_dispositions_from_turn_outcomes() {
    assert!(matches!(
        disposition(Disposition::Completed),
        hook::Disposition::Completed
    ));
    assert!(matches!(
        disposition(Disposition::LengthLimited),
        hook::Disposition::LengthLimited
    ));
    assert!(matches!(
        disposition(Disposition::Interrupted),
        hook::Disposition::Interrupted
    ));
    assert!(matches!(
        disposition(Disposition::ProviderFailure),
        hook::Disposition::ProviderFailure
    ));
    assert!(matches!(
        disposition(Disposition::InvalidCompletion),
        hook::Disposition::InvalidCompletion
    ));
    assert!(matches!(
        presentation(TurnPresentationOutcome::Completed),
        hook::TurnPresentationOutcome::Completed
    ));
    assert!(matches!(
        presentation(TurnPresentationOutcome::Failed),
        hook::TurnPresentationOutcome::Failed
    ));
    assert!(matches!(
        presentation(TurnPresentationOutcome::Paused),
        hook::TurnPresentationOutcome::Paused
    ));
    assert!(matches!(
        presentation(TurnPresentationOutcome::Interrupted),
        hook::TurnPresentationOutcome::Interrupted
    ));
}

#[test]
fn a_retried_call_preserves_the_step_and_attempt_on_the_wire() {
    let index = native_call_index(CallIndex {
        turn: 17,
        step: trogonai_harness_types::StepId::new(4),
        call: 3,
        attempt: 2,
    });
    assert_eq!((index.turn, index.step, index.call, index.attempt), (17, 4, 3, 2));
}
