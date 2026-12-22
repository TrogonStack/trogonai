//! Application-owned report ledger. Live execution is restricted to a disposable local sandbox.
mod constants;
mod delivery;
mod fixture;
mod live;
mod store;

use anyhow::{Context, Result, bail, ensure};
use prost::Message;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{
    valid_token,
    wire::{ReportCommand, ReportEvent, ReportSpec, report_command::Action, report_event::Fact},
};

pub use delivery::{Delivery, RecordedSlot};
pub use fixture::run_fixture;
pub use live::{LiveRequest, LiveResult, run_live};
pub use store::{ReportReceipt, ReportStore};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    WasmCloud,
    Kubernetes,
}

impl Provider {
    pub(crate) fn destination(self, app: &str) -> String {
        format!("t3code.due.v1.agent.{app}.{}", self.name())
    }

    pub(crate) fn live_policy(self) -> &'static str {
        match self {
            Self::Kubernetes => "local_kind_runc_v1",
            Self::WasmCloud => "local_wash_v1",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::WasmCloud => "wasmcloud",
            Self::Kubernetes => "kubernetes",
        }
    }

    pub fn fixture_spec(self, input_digest: String, deadline: u64) -> ReportSpec {
        ReportSpec {
            provider: self.name().into(),
            image_digest: digest(b"local-report-fixture-v1"),
            profile: "fixture_no_egress".into(),
            deadline,
            cpu_millis: 100,
            memory_bytes: 16 << 20,
            output_limit: 8192,
            format: "utf8".into(),
            input_digest,
            command_digest: match self {
                Self::WasmCloud => String::new(),
                Self::Kubernetes => digest(b"fixture-report"),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Planner,
    Adapter,
    Reconciler,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Planner => "planner",
            Self::Adapter => "adapter",
            Self::Reconciler => "reconciler",
        }
    }
}

fn required_role(action: &Action) -> &'static str {
    match action {
        Action::RecordOccurrence(_) => "subscriber",
        Action::SkipReport(_) | Action::RequestReportRun(_) => "planner",
        Action::BindReportLease(_) | Action::RequestReportCommand(_) => "adapter",
        Action::FlagUnknownRun(_)
        | Action::CompleteReport(_)
        | Action::FailReport(_)
        | Action::ConfirmReportCleanup(_) => "reconciler",
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Absent,
    Recorded,
    Skipped,
    Creating,
    CreationUnknown,
    Ready,
    Executing,
    ExecutionUnknown,
    Completed,
    Failed,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ReportView {
    pub version: u64,
    pub state: State,
    pub due_at: String,
    pub expired: bool,
    pub input_digest: String,
    pub policy_ref: String,
    pub source_event: String,
    pub operation_id: String,
    pub spec: Option<ReportSpec>,
    pub lease_id: String,
    pub worker_attempt: String,
    pub correlation_id: String,
    pub execution_key: String,
    pub result_ref: String,
    pub cleanup_receipt: String,
    pub diagnostic: String,
}

pub fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn occurrence_key(app: &str, schedule: &str, sequence: u64) -> String {
    digest(format!("report.v1/{app}/{schedule}/{sequence}").as_bytes())
}

pub fn operation_id(app: &str, schedule: &str, sequence: u64, spec: &ReportSpec) -> String {
    let slot = occurrence_key(app, schedule, sequence);
    digest(format!("create/{slot}/{}", digest(&spec.encode_to_vec())).as_bytes())
}

pub fn execution_key(operation: &str, lease: &str, command_digest: &str) -> String {
    digest(format!("run/{operation}/{lease}/{command_digest}").as_bytes())
}

fn present(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

impl ReportView {
    pub fn cleanup_pending(&self) -> bool {
        !self.lease_id.is_empty()
            && self.cleanup_receipt.is_empty()
            && matches!(self.state, State::Completed | State::Failed)
    }

    fn spec(&self) -> Result<&ReportSpec> {
        self.spec.as_ref().context("missing approved report spec")
    }

    fn phase(&self) -> Result<(&'static str, &str)> {
        match self.state {
            State::Creating | State::CreationUnknown => Ok(("create", &self.operation_id)),
            State::Executing | State::ExecutionUnknown => Ok(("execute", &self.execution_key)),
            State::Ready => Ok(("command", &self.lease_id)),
            State::Recorded => Ok(("admission", &self.source_event)),
            _ => bail!("report has no pending operation"),
        }
    }

    fn decide(&self, app: &str, command: &ReportCommand, now: u64) -> Result<ReportEvent> {
        ensure!(command.expected_version == self.version, "stale report version");
        let fact = match command.action.as_ref().context("missing report action")? {
            Action::RecordOccurrence(input) => {
                ensure!(self.state == State::Absent, "already recorded");
                delivery::validate_record(app, input)?;
                Fact::OccurrenceRecorded(input.clone())
            }
            Action::SkipReport(skip) => {
                ensure!(
                    self.state == State::Recorded && self.expired && skip.reason == "expired",
                    "not expired"
                );
                Fact::ReportSkipped(skip.clone())
            }
            Action::RequestReportRun(request) => {
                ensure!(self.state == State::Recorded && !self.expired, "report is ineligible");
                let spec = request.spec.as_ref().context("missing report spec")?;
                let provider = match spec.provider.as_str() {
                    "wasmcloud" => Provider::WasmCloud,
                    "kubernetes" => Provider::Kubernetes,
                    _ => bail!("unsupported provider"),
                };
                ensure!(
                    spec.deadline > now && spec.deadline - now <= 300,
                    "invalid launch deadline"
                );
                ensure!(
                    match self.policy_ref.as_str() {
                        "fixture_fixed_v1" => *spec == provider.fixture_spec(self.input_digest.clone(), spec.deadline),
                        _ =>
                            self.policy_ref == provider.live_policy()
                                && self.input_digest == provider.live_digest(&spec.image_digest)
                                && *spec == provider.live_spec(&spec.image_digest, spec.deadline)?,
                    },
                    "unapproved sandbox spec"
                );
                ensure!(
                    request.operation_id == operation_id(app, &command.schedule_id, command.occurrence_sequence, spec),
                    "wrong create identity"
                );
                Fact::ReportRunRequested(request.clone())
            }
            Action::BindReportLease(lease) => {
                ensure!(
                    matches!(self.state, State::Creating | State::CreationUnknown),
                    "no pending creation"
                );
                let spec = self.spec()?;
                ensure!(
                    lease.operation_id == self.operation_id
                        && lease.spec_digest == digest(&spec.encode_to_vec())
                        && lease.provider == spec.provider
                        && lease.allocated
                        && !lease.compensated
                        && lease.isolation_verified == (self.policy_ref == "fixture_fixed_v1")
                        && lease.idle == (spec.provider == "kubernetes"),
                    "unverified allocation"
                );
                ensure!(
                    valid_token(&lease.lease_id)
                        && valid_token(&lease.worker_attempt)
                        && present(&lease.correlation_id)
                        && present(&lease.broker_receipt_ref),
                    "incomplete lease receipt"
                );
                Fact::ReportLeaseBound(lease.clone())
            }
            Action::RequestReportCommand(request) => {
                let spec = self.spec()?;
                ensure!(
                    self.state == State::Ready && spec.provider == "kubernetes" && now < spec.deadline,
                    "command is ineligible"
                );
                ensure!(
                    request.lease_id == self.lease_id
                        && request.command_digest == spec.command_digest
                        && request.execution_key
                            == execution_key(&self.operation_id, &self.lease_id, &spec.command_digest),
                    "wrong command identity"
                );
                Fact::ReportCommandRequested(request.clone())
            }
            Action::FlagUnknownRun(unknown) => {
                ensure!(
                    matches!(self.state, State::Creating | State::Executing)
                        && self.phase()? == (&*unknown.phase, &*unknown.key)
                        && present(&unknown.diagnostic_ref),
                    "wrong unresolved operation"
                );
                Fact::ReportRunUncertain(unknown.clone())
            }
            Action::CompleteReport(done) => {
                ensure!(
                    matches!(self.state, State::Executing | State::ExecutionUnknown),
                    "no authorized execution"
                );
                let spec = self.spec()?;
                ensure!(
                    done.lease_id == self.lease_id
                        && done.execution_key == self.execution_key
                        && done.worker_attempt == self.worker_attempt,
                    "wrong execution"
                );
                ensure!(
                    present(&done.receipt_ref)
                        && done.exit_verified
                        && !done.truncated
                        && (spec.provider != "kubernetes" || present(&done.handle))
                        && !done.output.is_empty()
                        && done.output.len() as u64 <= spec.output_limit
                        && std::str::from_utf8(&done.output).is_ok()
                        && done.result_ref == digest(&done.output)
                        && (self.policy_ref == "fixture_fixed_v1"
                            || [Provider::WasmCloud, Provider::Kubernetes].into_iter().any(|provider| {
                                self.policy_ref == provider.live_policy()
                                    && done.output == provider.live_output(&self.input_digest)
                            })),
                    "missing or invalid report result"
                );
                Fact::ReportCompleted(done.clone())
            }
            Action::FailReport(failure) => {
                ensure!(
                    self.phase()? == (&*failure.phase, &*failure.key)
                        && failure.conclusive
                        && !failure.effect_possible
                        && present(&failure.reason)
                        && failure.reason != "timeout"
                        && present(&failure.failure_ref),
                    "failure requires conclusive evidence"
                );
                Fact::ReportFailed(failure.clone())
            }
            Action::ConfirmReportCleanup(clean) => {
                ensure!(
                    self.cleanup_pending()
                        && clean.lease_id == self.lease_id
                        && clean.worker_attempt == self.worker_attempt
                        && present(&clean.receipt_ref),
                    "wrong cleanup receipt"
                );
                Fact::ReportCleanupConfirmed(clean.clone())
            }
        };
        Ok(ReportEvent { fact: Some(fact) })
    }

    fn apply(&mut self, fact: &Fact) {
        self.version += 1;
        self.state = match fact {
            Fact::OccurrenceRecorded(slot) => {
                self.expired = slot.expired;
                self.due_at.clone_from(&slot.due_at);
                self.source_event.clone_from(&slot.source_event);
                self.policy_ref.clone_from(&slot.policy_ref);
                self.input_digest.clone_from(&slot.input_digest);
                State::Recorded
            }
            Fact::ReportSkipped(_) => State::Skipped,
            Fact::ReportRunRequested(request) => {
                self.operation_id.clone_from(&request.operation_id);
                self.spec.clone_from(&request.spec);
                State::Creating
            }
            Fact::ReportLeaseBound(lease) => {
                self.lease_id.clone_from(&lease.lease_id);
                self.worker_attempt.clone_from(&lease.worker_attempt);
                self.correlation_id.clone_from(&lease.correlation_id);
                if lease.provider == "wasmcloud" {
                    self.execution_key.clone_from(&self.operation_id);
                    State::Executing
                } else {
                    State::Ready
                }
            }
            Fact::ReportCommandRequested(command) => {
                self.execution_key.clone_from(&command.execution_key);
                State::Executing
            }
            Fact::ReportRunUncertain(unknown) => {
                self.diagnostic.clone_from(&unknown.diagnostic_ref);
                if unknown.phase == "create" {
                    State::CreationUnknown
                } else {
                    State::ExecutionUnknown
                }
            }
            Fact::ReportCompleted(done) => {
                self.result_ref.clone_from(&done.result_ref);
                State::Completed
            }
            Fact::ReportFailed(failure) => {
                self.diagnostic.clone_from(&failure.failure_ref);
                State::Failed
            }
            Fact::ReportCleanupConfirmed(clean) => {
                self.cleanup_receipt.clone_from(&clean.receipt_ref);
                self.state
            }
        };
    }
}
