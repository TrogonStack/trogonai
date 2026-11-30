//! The `task_contract` tool: the model drafts a definition of done, and may
//! only ever make an active one stricter.
//!
//! A run without a contract can still be held to one: the model proposes it,
//! and it holds the run only once something other than the model approves it.
//! A person at the terminal is asked first; with nobody to ask, the selected
//! approver component decides; with neither, the proposal stays a proposal.
//! Once a contract holds the run, the model can add checks and protect more
//! files at once, because that only ever narrows what counts as done, but it can
//! never remove, reorder or relax anything without another approval.
//!
//! Registered at the composition root: the tooling crate never names a concrete
//! tool. The contract lives in the run's [`ContractSlot`], which the turn reads
//! on every step, so a change made here is enforced from the next step.

mod constants;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::json_object::object;
use async_trait::async_trait;
use serde_json::{Map, Value};
use trogonai_harness_agent::contract_gate::{ActiveContract, ContractSlot, TightenError};
use trogonai_harness_contracts::{
    CallPresentation, LabelArgKind, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::{ApprovalDecision, ContractApprover, ContractChecker, Host};
use trogonai_harness_types::contract::{AcceptanceCheck, DEFAULT_CHECK_TIMEOUT, ProtectedPattern, TaskContract};
use trogonai_harness_types::{CheckId, ToolActivityKind, ToolName};

use super::run::{
    PermissionApprovalPromptResult, PermissionPromptAvailability, ReadPermissionApprovalFn, WritePermissionPromptFn,
};
use constants::DESCRIPTION;
pub(crate) use constants::TASK_CONTRACT_TOOL;

/// Finds the checker that judges contracts for a workspace root.
pub(crate) type CheckerFor = fn(PathBuf) -> Option<Arc<dyn ContractChecker>>;

/// Asks the person at the terminal, when there is one to ask.
#[derive(Clone)]
pub(crate) struct PersonPrompt {
    /// Writes the question; says whether anyone can answer it.
    pub(crate) write: WritePermissionPromptFn,
    /// Reads the answer to a question already written.
    pub(crate) read: ReadPermissionApprovalFn,
}

/// What approving a proposal came to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Approval {
    Approved { by: &'static str },
    Denied { reason: String },
    Unanswerable,
}

/// The `task_contract` tool.
pub(crate) struct TaskContractTool {
    spec: ToolSpec,
    slot: ContractSlot,
    checker_for: Option<CheckerFor>,
    person: Option<PersonPrompt>,
    policy: Option<Arc<dyn ContractApprover>>,
}

impl TaskContractTool {
    /// The tool this run offers the model, or `None` when no checker could
    /// judge a contract: a tool the model can see but never use would only
    /// invite calls that fail.
    pub(crate) fn offered(
        slot: ContractSlot,
        checker_for: Option<CheckerFor>,
        person: Option<PersonPrompt>,
        policy: Option<Arc<dyn ContractApprover>>,
    ) -> Option<Self> {
        checker_for.map(|checker_for| Self::new(slot, Some(checker_for), person, policy))
    }

    /// A tool changing the contract in `slot`.
    ///
    /// Without `checker_for` the tool is not offered: a contract nobody can
    /// judge would hold the run to nothing.
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            fallible_new,
            reason = "`TASK_CONTRACT_TOOL` is a shipped literal that is a valid tool name, so the name conversion cannot fail for any caller"
        )
    )]
    pub(crate) fn new(
        slot: ContractSlot,
        checker_for: Option<CheckerFor>,
        person: Option<PersonPrompt>,
        policy: Option<Arc<dyn ContractApprover>>,
    ) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(TASK_CONTRACT_TOOL).expect("static name"),
                description: DESCRIPTION.into(),
                input_schema: schema(),
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::ToolName,
            },
            slot,
            checker_for,
            person,
            policy,
        }
    }

    async fn approve(&self, draft: &TaskContract) -> Result<Approval, ToolError> {
        if let Some(person) = &self.person {
            match (person.write)(&summary(draft)) {
                Ok(PermissionPromptAvailability::Ready) => {
                    return match (person.read)().await {
                        Ok(PermissionApprovalPromptResult::Approve) => Ok(Approval::Approved { by: "the person" }),
                        Ok(_) => Ok(Approval::Denied {
                            reason: "the person declined it".to_owned(),
                        }),
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => Err(ToolError::Cancelled),
                        Err(_) => Ok(Approval::Denied {
                            reason: "the person's answer could not be read".to_owned(),
                        }),
                    };
                }
                Ok(PermissionPromptAvailability::Unavailable) | Err(_) => {}
            }
        }
        if let Some(policy) = &self.policy {
            return Ok(match policy.review(draft).await {
                Some(ApprovalDecision::Approve) => Approval::Approved {
                    by: "the approval policy",
                },
                Some(ApprovalDecision::Deny { reason }) => Approval::Denied { reason },
                None => Approval::Denied {
                    reason: "the approval policy gave no answer".to_owned(),
                },
            });
        }
        Ok(Approval::Unanswerable)
    }

    fn checker(&self, context: &ToolContext) -> Result<Arc<dyn ContractChecker>, ToolError> {
        let root = context
            .workspace_roots
            .first()
            .cloned()
            .ok_or_else(|| ToolError::Unsupported("this run has no workspace".to_owned()))?;
        self.checker_for
            .and_then(|checker_for| checker_for(root))
            .ok_or_else(|| ToolError::Unsupported("no contract checker is available".to_owned()))
    }

    async fn propose(&self, draft: TaskContract, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let checker = self.checker(context)?;
        match self.approve(&draft).await? {
            Approval::Unanswerable => Ok(ToolOutcome::text(format!(
                "Contract `{}` was not adopted: nobody can approve a contract in this run (no \
                 person at a terminal and no approval policy). Carry on without one.",
                draft.id()
            ))),
            Approval::Denied { reason } => Ok(ToolOutcome::text(format!(
                "Contract `{}` was not adopted: {reason}. You may propose a revised contract.",
                draft.id()
            ))),
            Approval::Approved { by } => {
                let active = ActiveContract::activate(draft, checker)
                    .await
                    .map_err(|error| ToolError::Failed(error.to_string()))?;
                let mut text = format!(
                    "Approved by {by}. This run is now held to contract `{}`: the harness runs \
                     its checks when you say you are done.\n\n",
                    active.contract().id()
                );
                describe(&mut text, &active);
                self.slot.hold(Arc::new(active));
                Ok(ToolOutcome::text(text))
            }
        }
    }

    async fn tighten(
        &self,
        change: impl FnOnce(&TaskContract) -> Result<TaskContract, String>,
    ) -> Result<ToolOutcome, ToolError> {
        let Some(active) = self.slot.current() else {
            return Err(ToolError::InvalidArguments(
                "no contract is active; use `propose` first".to_owned(),
            ));
        };
        let next = change(&active.contract()).map_err(ToolError::InvalidArguments)?;
        match active.tighten(next).await {
            Ok(()) => {
                let mut text = "The contract is now stricter.\n\n".to_owned();
                describe(&mut text, &active);
                Ok(ToolOutcome::text(text))
            }
            Err(error @ (TightenError::Loosens | TightenError::Invalid(_))) => {
                Err(ToolError::InvalidArguments(error.to_string()))
            }
            Err(error) => Err(ToolError::Failed(error.to_string())),
        }
    }
}

#[async_trait(?Send)]
impl Tool for TaskContractTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn is_available(&self, _host: &Host) -> bool {
        self.checker_for.is_some()
    }

    fn validate(&self, arguments: &Value) -> Result<(), String> {
        Request::parse(arguments).map(|_| ())
    }

    fn call_reads_only(&self, arguments: &Value) -> bool {
        matches!(Request::parse(arguments), Ok(Request::View))
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Write)
            .labelled("Setting contract", "Set contract")
            .naming(LabelArgKind::Action, "contract")
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        match Request::parse(&arguments).map_err(ToolError::InvalidArguments)? {
            Request::View => Ok(ToolOutcome::text(match self.slot.current() {
                Some(active) => {
                    let mut text = String::new();
                    describe(&mut text, &active);
                    text
                }
                None => "No task contract holds this run.".to_owned(),
            })),
            Request::Propose(draft) => self.propose(*draft, context).await,
            Request::AddCheck(check) => {
                self.tighten(|current| current.with_check(check).map_err(|error| error.to_string()))
                    .await
            }
            Request::Protect(patterns) => {
                self.tighten(|current| current.protecting(patterns).map_err(|error| error.to_string()))
                    .await
            }
        }
    }
}

/// One call, read from its arguments.
enum Request {
    View,
    Propose(Box<TaskContract>),
    AddCheck(AcceptanceCheck),
    Protect(Vec<ProtectedPattern>),
}

impl Request {
    fn parse(arguments: &Value) -> Result<Self, String> {
        let object = arguments.as_object().ok_or("arguments must be an object")?;
        let action = object
            .get("action")
            .and_then(Value::as_str)
            .ok_or("`action` is required: view, propose, add_check or protect")?;
        let rest: Map<String, Value> = object
            .iter()
            .filter(|(key, _)| key.as_str() != "action")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        match action {
            "view" if rest.is_empty() => Ok(Self::View),
            "view" => Err("`view` takes no other arguments".to_owned()),
            "propose" => TaskContract::from_json(&Value::Object(rest).to_string())
                .map(|draft| Self::Propose(Box::new(draft)))
                .map_err(|error| error.to_string()),
            "add_check" => {
                let id = rest
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or("`add_check` needs an `id`")?;
                let run = rest
                    .get("run")
                    .and_then(Value::as_array)
                    .ok_or("`add_check` needs `run`, the command as a list of words")?
                    .iter()
                    .map(|word| word.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                    .ok_or("every word of `run` must be a string")?;
                let timeout = match rest.get("timeout_secs") {
                    None => DEFAULT_CHECK_TIMEOUT,
                    Some(value) => Duration::from_secs(value.as_u64().ok_or("`timeout_secs` must be a whole number")?),
                };
                let id = CheckId::new(id).map_err(|error| error.to_string())?;
                AcceptanceCheck::new(id, run, timeout)
                    .map(Self::AddCheck)
                    .map_err(|error| error.to_string())
            }
            "protect" => {
                let patterns = rest
                    .get("patterns")
                    .and_then(Value::as_array)
                    .ok_or("`protect` needs `patterns`, a list of workspace-relative globs")?
                    .iter()
                    .map(|pattern| {
                        pattern
                            .as_str()
                            .ok_or_else(|| "every pattern must be a string".to_owned())
                            .and_then(|pattern| ProtectedPattern::new(pattern).map_err(|error| error.to_string()))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                if patterns.is_empty() {
                    return Err("`protect` needs at least one pattern".to_owned());
                }
                Ok(Self::Protect(patterns))
            }
            other => Err(format!(
                "unknown action `{other}`; use view, propose, add_check or protect"
            )),
        }
    }
}

fn schema() -> Value {
    object([
        ("type", Value::from("object")),
        (
            "properties",
            object([
                (
                    "action",
                    object([
                        ("type", Value::from("string")),
                        (
                            "enum",
                            Value::Array(vec![
                                Value::from("view"),
                                Value::from("propose"),
                                Value::from("add_check"),
                                Value::from("protect"),
                            ]),
                        ),
                        (
                            "description",
                            Value::from(
                                "view: show the contract in force. propose: draft a contract for approval. add_check / protect: make the active contract stricter.",
                            ),
                        ),
                    ]),
                ),
                (
                    "id",
                    object([
                        ("type", Value::from("string")),
                        (
                            "description",
                            Value::from("propose: the contract's name (optional). add_check: the new check's name."),
                        ),
                    ]),
                ),
                (
                    "goal",
                    object([
                        ("type", Value::from("string")),
                        (
                            "description",
                            Value::from("propose: what done means, in a sentence or two."),
                        ),
                    ]),
                ),
                (
                    "checks",
                    object([
                        ("type", Value::from("array")),
                        (
                            "description",
                            Value::from("propose: the acceptance checks, run in order from the workspace root."),
                        ),
                        (
                            "items",
                            object([
                                ("type", Value::from("object")),
                                (
                                    "properties",
                                    object([
                                        ("id", object([("type", Value::from("string"))])),
                                        (
                                            "run",
                                            object([
                                                ("type", Value::from("array")),
                                                ("items", object([("type", Value::from("string"))])),
                                                (
                                                    "description",
                                                    Value::from(
                                                        "The command as a list of words, never a shell string.",
                                                    ),
                                                ),
                                            ]),
                                        ),
                                        ("timeout_secs", object([("type", Value::from("integer"))])),
                                    ]),
                                ),
                                ("required", Value::Array(vec![Value::from("id"), Value::from("run")])),
                            ]),
                        ),
                    ]),
                ),
                (
                    "run",
                    object([
                        ("type", Value::from("array")),
                        ("items", object([("type", Value::from("string"))])),
                        ("description", Value::from("add_check: the command as a list of words.")),
                    ]),
                ),
                (
                    "timeout_secs",
                    object([
                        ("type", Value::from("integer")),
                        (
                            "description",
                            Value::from("add_check: seconds before the check counts as timed out."),
                        ),
                    ]),
                ),
                (
                    "protect",
                    object([
                        ("type", Value::from("array")),
                        ("items", object([("type", Value::from("string"))])),
                        (
                            "description",
                            Value::from(
                                "propose: workspace-relative globs of files the checks read, which must not change.",
                            ),
                        ),
                    ]),
                ),
                (
                    "patterns",
                    object([
                        ("type", Value::from("array")),
                        ("items", object([("type", Value::from("string"))])),
                        (
                            "description",
                            Value::from("protect: more workspace-relative globs to protect."),
                        ),
                    ]),
                ),
                (
                    "max_attempts",
                    object([
                        ("type", Value::from("integer")),
                        (
                            "description",
                            Value::from("propose: how many times you may claim to be done (default 3)."),
                        ),
                    ]),
                ),
            ]),
        ),
        ("required", Value::Array(vec![Value::from("action")])),
    ])
}

/// What a person is asked to approve: everything that would hold the run.
fn summary(draft: &TaskContract) -> String {
    let checks: Vec<String> = draft
        .checks()
        .iter()
        .map(|check| {
            std::iter::once(check.program())
                .chain(check.args().iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    let protected: Vec<&str> = draft.protected().iter().map(ProtectedPattern::as_str).collect();
    format!(
        "hold this run to task contract `{}`: {} | checks: {} | protects: {} | up to {} claims",
        draft.id(),
        draft.goal(),
        checks.join("; "),
        if protected.is_empty() {
            "nothing".to_owned()
        } else {
            protected.join(", ")
        },
        draft.budget().get()
    )
}

fn describe(text: &mut String, active: &ActiveContract) {
    let contract = active.contract();
    let _ = write!(text, "Contract `{}`: {}\nChecks:", contract.id(), contract.goal());
    for check in contract.checks() {
        let command = std::iter::once(check.program())
            .chain(check.args().iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        let _ = write!(text, "\n- `{}`: {command}", check.id());
    }
    if !contract.protected().is_empty() {
        text.push_str("\nProtected:");
        for pattern in contract.protected() {
            let _ = write!(text, "\n- `{}`", pattern.as_str());
        }
    }
    let _ = write!(
        text,
        "\nClaims used: {} of {}.",
        active.claims_used(),
        contract.budget().get()
    );
}

#[cfg(test)]
mod tests;
