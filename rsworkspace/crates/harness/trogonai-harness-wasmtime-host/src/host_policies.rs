//! Host-selected policy components for non-hosted guest turns.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, OwnedMutexGuard};
use wasmtime::component::{Accessor, HasSelf};

use crate::HostState;
use crate::component_roles::hook::HookComponent;
use crate::component_roles::hook::types as hook;
use crate::core::trogonstack::trogonai::{host_contracts, host_lifecycle_hooks, host_model_call};
use crate::core::trogonstack::trogonai_contract::types as contract;
use crate::core::trogonstack::trogonai_model_call::types as model_call;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::contract_checker::CheckerError;
use trogonai_harness_host::model_call_plugin::{
    AfterCall, BeforeCall, CallDecision, CallIndex, ConversationShape, ModelCallConnector,
};
use trogonai_harness_types::contract::{
    AcceptanceCheck, AttemptBudget, Baseline, CheckOutcome, ContractVerdict, PathChangeKind, ProtectedPattern,
    TaskContract,
};
use trogonai_harness_types::{CheckId, ContractId, ModelId};
use trogonai_harness_types::{ContentHash, ProviderUsage, StepId};

/// The lifecycle components the host selected, in registration order.
pub struct HostLifecycleHooks {
    components: Vec<Arc<Mutex<HookComponent>>>,
    registrations: Vec<hook::Registration>,
}

/// The only contract a guest may ask this host to check.
pub(crate) struct HostContractBinding {
    remaining: u8,
    contract: TaskContract,
    root: PathBuf,
    baseline: Baseline,
}

impl HostState {
    /// Binds one host-approved contract to the host workspace and pins its baseline.
    ///
    /// # Errors
    /// Returns an error if a timeout loses precision on the wire, the workspace or checker is unavailable,
    /// the approver rejects the contract, or a protected file cannot be read.
    pub async fn bind_host_contract(&mut self, contract: TaskContract) -> Result<(), CheckerError> {
        self.contract_binding = None;
        if contract
            .checks()
            .iter()
            .any(|check| !check.timeout().subsec_nanos().is_multiple_of(1_000_000))
        {
            return Err(CheckerError::Failed(
                "host contract timeouts must use whole milliseconds".to_owned(),
            ));
        }
        let component = self
            .contract_checker
            .clone()
            .ok_or_else(|| CheckerError::Failed("no contract checker was selected".to_owned()))?;
        let root = self
            .policy
            .workspace_info()
            .map_err(|_| CheckerError::Failed("the host workspace is unavailable".to_owned()))?
            .map(|info| PathBuf::from(info.root))
            .ok_or_else(|| CheckerError::Failed("the host named no workspace".to_owned()))?;
        let root = canonical_workspace(&root)?;
        if let Some(approver) = &self.contract_approver {
            match approver.approver().review(&contract).await {
                Some(trogonai_harness_host::ApprovalDecision::Approve) => {}
                Some(trogonai_harness_host::ApprovalDecision::Deny { reason }) => {
                    return Err(CheckerError::Failed(reason));
                }
                None => return Err(CheckerError::Failed("the contract approver did not answer".to_owned())),
            }
        }
        let baseline = component.checker(root.clone()).baseline(&contract).await?;
        self.contract_binding = Some(HostContractBinding {
            remaining: contract.budget().get(),
            contract,
            root,
            baseline,
        });
        Ok(())
    }
}

impl HostLifecycleHooks {
    /// Admits at most the native hook runtime's component limit.
    ///
    /// # Errors
    /// Returns an error when two components register under one name.
    pub fn new(components: Vec<HookComponent>) -> anyhow::Result<Self> {
        anyhow::ensure!(components.len() <= 64, "too many host lifecycle hook components");
        let mut registrations = Vec::with_capacity(components.len());
        let components = components
            .into_iter()
            .map(|component| {
                let events = [
                    hook::HookEvent::PreToolUse,
                    hook::HookEvent::Stop,
                    hook::HookEvent::PostTurnEnd,
                    hook::HookEvent::AttentionRequired,
                    hook::HookEvent::TurnStart,
                    hook::HookEvent::SessionStart,
                    hook::HookEvent::SessionEnd,
                    hook::HookEvent::PrepareRequest,
                ]
                .into_iter()
                .filter(|event| component.handles(*event))
                .collect();
                registrations.push(hook::Registration {
                    name: component.name().to_owned(),
                    events,
                });
                Arc::new(Mutex::new(component))
            })
            .collect();
        let mut names = registrations
            .iter()
            .map(|registration| registration.name.as_str())
            .collect::<Vec<_>>();
        names.sort_unstable();
        anyhow::ensure!(
            names.windows(2).all(|window| window[0] != window[1]),
            "two host lifecycle hook components registered under one name"
        );
        Ok(Self {
            components,
            registrations,
        })
    }
}

fn hook_failed() -> hook::HandlerError {
    hook::HandlerError::Failed("host lifecycle hook failed".to_owned())
}

fn hook_component(
    accessor: &Accessor<HostState, HasSelf<HostState>>,
    handler: u32,
    event: hook::HookEvent,
) -> Result<OwnedMutexGuard<HookComponent>, hook::HandlerError> {
    let component = accessor
        .with(|mut access| {
            access
                .get()
                .lifecycle_hooks
                .as_ref()
                .and_then(|hooks| hooks.components.get(handler as usize).cloned())
        })
        .ok_or_else(hook_failed)?;
    let component = component.try_lock_owned().map_err(|_| hook_failed())?;
    if !component.handles(event) {
        return Err(hook_failed());
    }
    Ok(component)
}

impl host_lifecycle_hooks::Host for HostState {}
impl host_contracts::Host for HostState {}
impl host_model_call::Host for HostState {}

impl host_lifecycle_hooks::HostWithStore<HostState> for HasSelf<HostState> {
    async fn registrations(accessor: &Accessor<HostState, Self>) -> Vec<hook::Registration> {
        accessor
            .with(|mut access| {
                access
                    .get()
                    .lifecycle_hooks
                    .as_ref()
                    .map(|hooks| hooks.registrations.clone())
            })
            .unwrap_or_default()
    }

    async fn session_start(
        accessor: &Accessor<HostState, Self>,
        handler: u32,
        input: hook::SessionStartInput,
    ) -> Result<(), hook::HandlerError> {
        hook_component(accessor, handler, hook::HookEvent::SessionStart)?
            .session_start(input)
            .await
            .map_err(|_| hook_failed())
    }

    async fn session_end(
        accessor: &Accessor<HostState, Self>,
        handler: u32,
        input: hook::SessionEndInput,
    ) -> Result<(), hook::HandlerError> {
        hook_component(accessor, handler, hook::HookEvent::SessionEnd)?
            .session_end(input)
            .await
            .map_err(|_| hook_failed())
    }

    async fn turn_start(
        accessor: &Accessor<HostState, Self>,
        handler: u32,
        input: hook::TurnStartInput,
    ) -> Result<(), hook::HandlerError> {
        hook_component(accessor, handler, hook::HookEvent::TurnStart)?
            .turn_start(input)
            .await
            .map_err(|_| hook_failed())
    }

    async fn prepare_request(
        accessor: &Accessor<HostState, Self>,
        handler: u32,
        input: hook::PrepareRequestInput,
    ) -> Result<hook::PrepareRequestAction, hook::HandlerError> {
        hook_component(accessor, handler, hook::HookEvent::PrepareRequest)?
            .prepare_request(input)
            .await
            .map_err(|_| hook_failed())
    }

    async fn pre_tool_use(
        accessor: &Accessor<HostState, Self>,
        handler: u32,
        input: hook::PreToolUseInput,
    ) -> Result<hook::PreToolUseAction, hook::HandlerError> {
        hook_component(accessor, handler, hook::HookEvent::PreToolUse)?
            .pre_tool_use(input)
            .await
            .map_err(|_| hook_failed())
    }

    async fn stop(
        accessor: &Accessor<HostState, Self>,
        handler: u32,
        input: hook::StopInput,
    ) -> Result<hook::StopAction, hook::HandlerError> {
        hook_component(accessor, handler, hook::HookEvent::Stop)?
            .stop(input)
            .await
            .map_err(|_| hook_failed())
    }

    async fn post_turn_end(
        accessor: &Accessor<HostState, Self>,
        handler: u32,
        input: hook::PostTurnEndInput,
    ) -> Result<(), hook::HandlerError> {
        hook_component(accessor, handler, hook::HookEvent::PostTurnEnd)?
            .post_turn_end(input)
            .await
            .map_err(|_| hook_failed())
    }

    async fn attention_required(
        accessor: &Accessor<HostState, Self>,
        handler: u32,
        input: hook::AttentionRequiredInput,
    ) -> Result<(), hook::HandlerError> {
        hook_component(accessor, handler, hook::HookEvent::AttentionRequired)?
            .attention_required(input)
            .await
            .map_err(|_| hook_failed())
    }
}

fn before_input(input: model_call::BeforeCallInput) -> BeforeCall {
    BeforeCall {
        call: native_call_index(input.call),
        shape: ConversationShape {
            messages: input.shape.messages,
            user_messages: input.shape.user_messages,
            assistant_messages: input.shape.assistant_messages,
            tool_results: input.shape.tool_results,
            tool_calls: input.shape.tool_calls,
            text_bytes: input.shape.text_bytes,
        },
        excerpts: Vec::new(),
    }
}

const fn native_call_index(call: model_call::CallIndex) -> CallIndex {
    CallIndex {
        turn: call.turn,
        step: StepId::new(call.step),
        call: call.call,
        attempt: call.attempt,
    }
}

fn decision_out(decision: CallDecision) -> model_call::CallDecision {
    match decision {
        CallDecision::Keep => model_call::CallDecision::Keep,
        CallDecision::Abort => model_call::CallDecision::Abort,
        CallDecision::Append(text) => model_call::CallDecision::Append(text),
    }
}

impl host_model_call::HostWithStore<HostState> for HasSelf<HostState> {
    async fn available(accessor: &Accessor<HostState, Self>) -> bool {
        accessor.with(|mut access| access.get().model_call.is_some())
    }

    async fn before_call(
        accessor: &Accessor<HostState, Self>,
        input: model_call::BeforeCallInput,
    ) -> model_call::CallDecision {
        if !input.excerpts.is_empty() {
            return model_call::CallDecision::Abort;
        }
        let Some(component) = accessor.with(|mut access| access.get().model_call.clone()) else {
            return model_call::CallDecision::Abort;
        };
        // The connector returns a thread-local future. Wasmtime can move a suspended import.
        tokio::task::spawn_blocking(move || futures_executor::block_on(component.before_call(before_input(input))))
            .await
            .ok()
            .and_then(Result::ok)
            .map_or(model_call::CallDecision::Abort, decision_out)
    }

    async fn after_call(accessor: &Accessor<HostState, Self>, input: model_call::AfterCallInput) -> Option<String> {
        let component = accessor.with(|mut access| access.get().model_call.clone())?;
        let model = ModelId::new(input.model).ok()?;
        let input = AfterCall {
            call: native_call_index(input.call),
            model,
            usage: ProviderUsage {
                input_tokens: input.usage.input_tokens,
                output_tokens: input.usage.output_tokens,
                ..ProviderUsage::default()
            },
            replaced: input.replaced,
            reply_tool_calls: input.reply_tool_calls,
        };
        tokio::task::spawn_blocking(move || futures_executor::block_on(component.after_call(input)))
            .await
            .ok()?
            .ok()?
    }
}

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
    let failed = |error: String| CheckerError::Failed(error);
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

fn checker_error_out(error: CheckerError) -> contract::CheckerError {
    match error {
        CheckerError::Failed(reason) => contract::CheckerError::Failed(reason),
        CheckerError::Unreadable { path, reason } => {
            contract::CheckerError::Unreadable(contract::UnreadableFile { path, reason })
        }
        CheckerError::Cancelled => contract::CheckerError::Cancelled,
    }
}

fn baseline_out(baseline: Baseline) -> contract::Baseline {
    contract::Baseline {
        files: baseline
            .files()
            .map(|(path, hash)| contract::ProtectedFile {
                path: path.to_owned(),
                sha256: hash.to_string(),
            })
            .collect(),
    }
}

fn baseline_in(baseline: contract::Baseline) -> Result<Baseline, CheckerError> {
    let files = baseline
        .files
        .into_iter()
        .map(|file| {
            let hash = ContentHash::parse(&file.sha256)
                .ok_or_else(|| CheckerError::Failed("invalid baseline digest".to_owned()))?;
            Ok((file.path, hash))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Baseline::new(files))
}

fn verdict_out(verdict: ContractVerdict) -> contract::Verdict {
    match verdict {
        ContractVerdict::Met { passed } => {
            contract::Verdict::Met(passed.into_iter().map(|id| id.to_string()).collect())
        }
        ContractVerdict::Unmet { reports } => contract::Verdict::Unmet(
            reports
                .into_iter()
                .map(|report| contract::CheckReport {
                    id: report.id().to_string(),
                    outcome: match report.outcome() {
                        CheckOutcome::Passed => contract::CheckOutcome::Passed,
                        CheckOutcome::Failed { code, tail } => contract::CheckOutcome::Failed(contract::FailedCheck {
                            code: *code,
                            tail: tail.clone(),
                        }),
                        CheckOutcome::TimedOut { tail } => contract::CheckOutcome::TimedOut(tail.clone()),
                        CheckOutcome::Unavailable { reason } => contract::CheckOutcome::Unavailable(reason.clone()),
                    },
                })
                .collect(),
        ),
        ContractVerdict::Tampered { changes } => contract::Verdict::Tampered(
            changes
                .into_iter()
                .map(|change| contract::PathChange {
                    path: change.path().to_owned(),
                    kind: match change.kind() {
                        PathChangeKind::Added => contract::PathChangeKind::Added,
                        PathChangeKind::Modified => contract::PathChangeKind::Modified,
                        PathChangeKind::Removed => contract::PathChangeKind::Removed,
                    },
                })
                .collect(),
        ),
    }
}

fn workspace_root(accessor: &Accessor<HostState, HasSelf<HostState>>) -> Result<PathBuf, CheckerError> {
    let info = accessor
        .with(|mut access| access.get().policy.workspace_info())
        .map_err(|_| CheckerError::Failed("the host workspace is unavailable".to_owned()))?
        .ok_or_else(|| CheckerError::Failed("the host named no workspace".to_owned()))?;
    canonical_workspace(std::path::Path::new(&info.root))
}

fn canonical_workspace(root: &std::path::Path) -> Result<PathBuf, CheckerError> {
    if !root.is_absolute() || !root.is_dir() {
        return Err(CheckerError::Failed(
            "the host workspace must be an absolute directory".to_owned(),
        ));
    }
    root.canonicalize()
        .map_err(|_| CheckerError::Failed("the host workspace is unavailable".to_owned()))
}

impl HostContractBinding {
    fn verify(&self, contract: &TaskContract, root: &std::path::Path) -> Result<(), CheckerError> {
        // A tighter contract can still add a command. Only the host may bind executable checks.
        if contract != &self.contract || root != self.root {
            return Err(CheckerError::Failed(
                "the contract or workspace differs from the host binding".to_owned(),
            ));
        }
        Ok(())
    }

    fn claim(&mut self, baseline: &Baseline) -> Result<(), CheckerError> {
        if baseline != &self.baseline {
            return Err(CheckerError::Failed(
                "the protected baseline differs from the host binding".to_owned(),
            ));
        }
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or_else(|| CheckerError::Failed("the contract attempt budget is exhausted".to_owned()))?;
        Ok(())
    }
}

fn with_binding<T>(
    accessor: &Accessor<HostState, HasSelf<HostState>>,
    input: contract::Contract,
    action: impl FnOnce(&mut HostContractBinding) -> Result<T, CheckerError>,
) -> Result<T, CheckerError> {
    let native = contract_in(input)?;
    let root = workspace_root(accessor)?;
    accessor.with(|mut access| {
        let binding = access
            .get()
            .contract_binding
            .as_mut()
            .ok_or_else(|| CheckerError::Failed("no host-bound contract is active".to_owned()))?;
        binding.verify(&native, &root)?;
        action(binding)
    })
}

struct CheckCancellation(CancelToken);

impl Drop for CheckCancellation {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl host_contracts::HostWithStore<HostState> for HasSelf<HostState> {
    async fn active(accessor: &Accessor<HostState, Self>) -> Option<contract::Contract> {
        accessor.with(|mut access| {
            access
                .get()
                .contract_binding
                .as_ref()
                .map(|binding| contract_out(&binding.contract))
        })
    }

    async fn take_baseline(
        accessor: &Accessor<HostState, Self>,
        input: contract::Contract,
    ) -> Result<contract::Baseline, contract::CheckerError> {
        with_binding(accessor, input, |binding| Ok(baseline_out(binding.baseline.clone()))).map_err(checker_error_out)
    }

    async fn evaluate(
        accessor: &Accessor<HostState, Self>,
        input: contract::Contract,
        baseline: contract::Baseline,
    ) -> Result<contract::Verdict, contract::CheckerError> {
        let component = accessor
            .with(|mut access| access.get().contract_checker.clone())
            .ok_or_else(|| contract::CheckerError::Failed("no contract checker was selected".to_owned()))?;
        let offered = baseline_in(baseline).map_err(checker_error_out)?;
        let (bound, root, pinned) = with_binding(accessor, input, |binding| {
            binding.claim(&offered)?;
            Ok((binding.contract.clone(), binding.root.clone(), binding.baseline.clone()))
        })
        .map_err(checker_error_out)?;
        let cancel = CheckCancellation(CancelToken::new());
        let interruption = accessor.with(|mut access| access.get().interruption());
        let checker = component.checker(root);
        let token = cancel.0.clone();
        tokio::select! {
            biased;
            () = interruption.until_requested() => Err(contract::CheckerError::Cancelled),
            result = tokio::task::spawn_blocking(move || futures_executor::block_on(checker.evaluate(&bound, &pinned, &token))) => {
                result.map_err(|_| contract::CheckerError::Failed("contract worker stopped".to_owned()))?
                    .map(verdict_out).map_err(checker_error_out)
            }
        }
    }
}

#[cfg(test)]
mod tests;
