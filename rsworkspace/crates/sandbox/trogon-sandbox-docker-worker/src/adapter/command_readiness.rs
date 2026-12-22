//! The worker's answer to the public `command_readiness` probe for one lease it holds.
//!
//! The probe is the worker's public evidence that a lease's sandbox can run commands through its sealed
//! supervisor: the exact binding is refused unless it names the live assignment this worker holds, and the
//! runtime answer judges the lease's isolation by the same evidence a strong launch requires
//! ([`DockerWorkerProvider::probe_native_isolation`]).

use std::num::NonZeroU32;
use std::time::SystemTime;

use trogon_sandbox_contract::{
    CommandReadinessDeniedReason, CommandReadinessRequest, CommandReadinessResponse, CommandReadinessRuntime,
    CommandReadinessUnavailableReason, CommandReadinessUnsupportedReason, Digest, ProviderKind, WorkerId,
};
use trogon_sandbox_protocol::{SignedSubject, VerifiedVerbScope, classify_subject, global_verifier, subjects};

use super::controlled::NativeProbeOutcome;
use super::*;

impl DockerWorkerProvider {
    /// Answers a `command_readiness` probe: `binding` on `subject`, verified as `scope`, for the lease it names.
    ///
    /// A binding that does not name exactly the tenant, provider, worker, live assignment and native sandbox of a
    /// lease this worker holds is refused. A held lease answers by its runtime and isolation: `ready` with the
    /// sealed supervisor a strong launch would run, `unsupported` for a lease whose isolation can never support
    /// one, and `unavailable` for one that should but cannot be proven right now. Every refusal is a typed
    /// denial, so a probe never waits out its timeout on this worker.
    pub async fn answer_command_readiness(
        &self,
        worker_id: &WorkerId,
        subject: &str,
        payload: &[u8],
        scope: Option<&VerifiedVerbScope>,
    ) -> CommandReadinessResponse {
        let denied = |reason| CommandReadinessResponse::Denied { reason };
        if payload.len() > CommandReadinessRequest::MAX_BYTES {
            return denied(CommandReadinessDeniedReason::InvalidRequest);
        }
        let Ok(binding) = serde_json::from_slice::<CommandReadinessRequest>(payload) else {
            return denied(CommandReadinessDeniedReason::InvalidRequest);
        };
        let Some(SignedSubject::WorkerCommandReadiness {
            provider,
            worker,
            lease,
        }) = classify_subject(subject)
        else {
            return denied(CommandReadinessDeniedReason::InvalidRequest);
        };
        if provider.as_str() != subjects::provider_token(ProviderKind::LocalDocker)
            || worker != *worker_id
            || lease != *binding.lease_id()
        {
            return denied(CommandReadinessDeniedReason::InvalidRequest);
        }
        let Some(scope) = scope.filter(|scope| scope.matches(subject, payload)) else {
            return denied(CommandReadinessDeniedReason::InvalidRequest);
        };
        // The fence the worker's own dispatch admission recorded: only the exact live assignment may be probed.
        if global_verifier()
            .recheck_command_readiness_scope(scope, SystemTime::now())
            .is_err()
        {
            return denied(if scope.scope().tenant != *binding.tenant() {
                CommandReadinessDeniedReason::ForeignBinding
            } else {
                CommandReadinessDeniedReason::UnknownBinding
            });
        }
        let held = self.active.lock().await.get(binding.lease_id().as_str()).cloned();
        let Some(held) = held else {
            return denied(CommandReadinessDeniedReason::UnknownBinding);
        };
        if held.request.tenant != *binding.tenant() || binding.provider() != ProviderKind::LocalDocker {
            return denied(CommandReadinessDeniedReason::ForeignBinding);
        }
        if binding.target().worker_id != *worker_id {
            return denied(CommandReadinessDeniedReason::ForeignBinding);
        }
        let Some(target) = held.bound_target() else {
            return CommandReadinessResponse::Unsupported {
                binding,
                reason: CommandReadinessUnsupportedReason::LegacyAssignment,
            };
        };
        if binding.target().attempt_id != target.attempt_id || Some(binding.target().epoch) != target.epoch {
            return denied(CommandReadinessDeniedReason::UnknownBinding);
        }
        if binding.sandbox_id().as_str() != held.container_id {
            return denied(CommandReadinessDeniedReason::ForeignBinding);
        }
        if self.command_runtime.is_none() {
            return CommandReadinessResponse::Unsupported {
                binding,
                reason: CommandReadinessUnsupportedReason::RuntimeNotConfigured,
            };
        }
        let Some(mount) = held.runtime_mount.clone() else {
            return CommandReadinessResponse::Unavailable {
                binding,
                reason: CommandReadinessUnavailableReason::RuntimeUnavailable,
            };
        };
        let user = binding.run_as_user().cloned();
        match self
            .probe_native_isolation(&held.container_id, &mount, user.as_ref())
            .await
        {
            NativeProbeOutcome::Ready(mount) => {
                let Some(protocol) = NonZeroU32::new(sandbox_command_supervisor::protocol::VERSION)
                    .filter(|protocol| *protocol == CommandReadinessRuntime::PROTOCOL)
                else {
                    return CommandReadinessResponse::Unavailable {
                        binding,
                        reason: CommandReadinessUnavailableReason::CustodyUnavailable,
                    };
                };
                match Digest::new(format!("sha256:{}", mount.digest)) {
                    Ok(sha256) => CommandReadinessResponse::Ready {
                        binding,
                        runtime: CommandReadinessRuntime { sha256, protocol },
                    },
                    Err(_) => CommandReadinessResponse::Unavailable {
                        binding,
                        reason: CommandReadinessUnavailableReason::CustodyUnavailable,
                    },
                }
            }
            NativeProbeOutcome::IncompatibleIsolation => CommandReadinessResponse::Unsupported {
                binding,
                reason: CommandReadinessUnsupportedReason::IncompatibleIsolation,
            },
            NativeProbeOutcome::Unavailable(reason) => CommandReadinessResponse::Unavailable { binding, reason },
        }
    }
}

#[cfg(test)]
mod tests;
