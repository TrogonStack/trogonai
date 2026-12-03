use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use trogon_sandbox_contract::{
    DarwinGuestRelays, DispatchTarget, GitCredentialOperation, LeaseAccounting, LeaseAttemptIdentity, LeaseError,
    LeaseRecord, LeaseStatus, ProviderKind, PullSecretId, WorkspaceSource,
};
use trogon_sandbox_protocol::credential_references;
use trogon_sandbox_workspace_slots::ReservationId;

use super::BrokerCore;
use crate::git_relay_config::GitRelayAuthorization;
use crate::git_relay_service::GitRelayService;

impl BrokerCore {
    pub(crate) fn with_git_relay(mut self, relay: Arc<GitRelayService>) -> Self {
        self.git_relay = Some(relay);
        self
    }

    pub(super) async fn git_relay_authorization(
        &self,
        record: &LeaseRecord,
        relays: DarwinGuestRelays,
    ) -> Result<Vec<GitRelayAuthorization>, LeaseError> {
        let denied = || LeaseError::InvalidSpec {
            reason: "Git relay requires an authorized native Darwin workspace reservation".into(),
        };
        let service = self.git_relay.as_ref().ok_or_else(denied)?;
        if !super::lease_delete::is_managed_workspace_lease(record)
            || record.spec.no_ttl().is_unbounded()
            || !credential_references(&record.spec).is_empty()
        {
            return Err(denied());
        }
        let WorkspaceSource::HostMount { path, .. } = record.spec.workspace() else {
            return Err(denied());
        };
        let worker_id = record.worker_id.clone().ok_or_else(denied)?;
        let dispatch = record.dispatch_attempt.as_ref().ok_or_else(denied)?;
        if dispatch.epoch.is_none()
            || dispatch.accounting != LeaseAccounting::Tenant
            || record.epoch != dispatch.epoch
            || dispatch.cleanup_reason.is_some()
            || dispatch.cleanup_started_at.is_some()
            || dispatch.sandbox_lost
        {
            return Err(denied());
        }
        let id: ReservationId = dispatch.idempotency_key.as_str().parse().map_err(|_| denied())?;
        let attempt = LeaseAttemptIdentity {
            lease_id: record.lease_id.clone(),
            provider: record.provider,
            target: DispatchTarget {
                worker_id,
                attempt_id: dispatch.id.clone(),
                epoch: dispatch.epoch,
            },
        };
        let grants = service.grants.clone();
        let tenant = record.tenant.clone();
        let slot = PathBuf::from(path);
        let mut authorized = tokio::task::spawn_blocking(move || grants.authorize(&tenant, &attempt, &slot, id))
            .await
            .map_err(|error| relay_error("read Git relay workspace reservation", &error))?
            .map_err(|error| relay_error("validate Git relay workspace reservation", &error))?;
        authorized.retain(|grant| match grant.binding.operation {
            GitCredentialOperation::Fetch => relays.git_fetch,
            GitCredentialOperation::Push => relays.git_push,
        });
        if authorized.len() != usize::from(relays.git_fetch) + usize::from(relays.git_push) {
            return Err(denied());
        }
        Ok(authorized)
    }

    pub(super) fn listen_git_relay(
        &self,
        authorization: Vec<GitRelayAuthorization>,
        revision: u64,
    ) -> Result<(), LeaseError> {
        let relay = self
            .git_relay
            .as_ref()
            .zip(self.self_handle.get().and_then(std::sync::Weak::upgrade));
        let Some((service, core)) = relay else {
            return Err(LeaseError::Backend {
                message: "Git relay listener is unavailable".into(),
            });
        };
        service
            .listen(&core, authorization, revision)
            .map_err(|error| relay_error("start the Git relay", &error))
    }

    pub(crate) async fn restore_git_relays(&self) -> anyhow::Result<()> {
        let Some(service) = self.git_relay.as_ref() else {
            return Ok(());
        };
        for record in self.active_leases.all().await? {
            if record.provider != ProviderKind::DarwinVm
                || !matches!(record.status, LeaseStatus::Pending | LeaseStatus::Running)
                || record.deadline <= SystemTime::now()
            {
                continue;
            }
            let Some(relays) = git_relay_routes(&record) else {
                continue;
            };
            let restored = async {
                let authorization = self
                    .git_relay_authorization(&record, relays)
                    .await
                    .map_err(|error| anyhow::anyhow!("{error:?}"))?;
                let references = git_relay_references(&authorization);
                let Some(revision) = service
                    .restore_revision(&record.tenant, &record.lease_id, &references)
                    .await?
                else {
                    return Ok::<_, anyhow::Error>(());
                };
                self.listen_git_relay(authorization, revision)
                    .map_err(|error| anyhow::anyhow!("{error:?}"))
            }
            .await;
            if let Err(error) = restored {
                tracing::warn!(lease_id = %record.lease_id, %error, "could not restore Git relay for lease");
            }
        }
        Ok(())
    }
}

pub(super) fn git_relay_routes(record: &LeaseRecord) -> Option<DarwinGuestRelays> {
    if record.provider != ProviderKind::DarwinVm {
        return None;
    }
    record
        .spec
        .network_policy()
        .and_then(DarwinGuestRelays::from_policy)
        .filter(|relays| relays.wants_git())
}

pub(super) fn git_relay_references(authorization: &[GitRelayAuthorization]) -> HashSet<PullSecretId> {
    authorization
        .iter()
        .map(|grant| grant.binding.reference.clone())
        .collect()
}

fn relay_error(message: &'static str, error: &dyn std::fmt::Display) -> LeaseError {
    tracing::warn!(%error, operation = message, "Git relay setup failed");
    LeaseError::Backend {
        message: message.into(),
    }
}
