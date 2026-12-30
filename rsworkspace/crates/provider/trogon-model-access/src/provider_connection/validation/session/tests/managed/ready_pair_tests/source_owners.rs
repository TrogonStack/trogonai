//! Independent durable SourceAccessPins for Ready-pair recovery admission.
//!
//! Issuance happens once per Session through the broker source issuer. Each
//! reopen rebuilds registry and configuration readers on the service connection
//! and admits only the retained pins.

use std::{sync::Arc, time::Duration};

use trogon_nats::NatsToken;
use trogon_session_plan::PlanOwners;
use trogon_session_store::SessionAdmissionLease;

use super::super::plan;
use super::approvals::expiry;
use super::{Broker, ManagedSession, Routes};
use crate::provider_connection::validation::session::{AttemptApprovals, GrantError, SourceAccessPins};

/// Exact independent source grants and inventory retained for Session recovery.
pub(super) struct SourceOwners {
    grants: [SourceAccessPins; 3],
    inventory: Arc<plan::Inventory>,
    executor_revision: u64,
    source_expiry: u64,
}

impl SourceOwners {
    /// Mint distinct durable pins for launch owner, history caller, and outcome
    /// writer once. Replacements can only read these grants.
    pub(super) async fn issue(broker: &Broker, session: &ManagedSession, routes: &Routes) -> Self {
        let tenant = routes.tenant.clone();
        let inventory = session.history.owners.inventory.clone();
        let access = AttemptApprovals::open(&broker.source_issuer().await, tenant.clone())
            .await
            .unwrap();
        let reader = AttemptApprovals::open(&broker.approval_reader().await, tenant.clone())
            .await
            .unwrap();

        let executor = SourceAccessPins {
            tenant,
            key: session.history.key.clone(),
            grant_id: NatsToken::new("executor").unwrap(),
            caller: plan::launch_owner(),
            plan_digest: inventory.plan_digest,
        };
        let caller = SourceAccessPins {
            grant_id: NatsToken::new("caller").unwrap(),
            caller: session.history.caller.clone(),
            ..executor.clone()
        };
        let outcome = SourceAccessPins {
            grant_id: NatsToken::new("outcome").unwrap(),
            caller: plan::outcome_writer(),
            ..executor.clone()
        };

        let source_expiry = expiry();
        let issued = access.approve_source(&executor, source_expiry).await.unwrap();
        assert_eq!(access.approve_source(&executor, source_expiry).await.unwrap(), issued);
        for missing in [&caller, &outcome] {
            assert!(matches!(
                reader.watch_source(missing.clone()).await,
                Err(GrantError::Denied)
            ));
        }
        let revision = access.approve_source(&caller, source_expiry).await.unwrap();
        assert!(matches!(
            access.revoke_source(&executor, revision).await,
            Err(GrantError::Denied)
        ));
        access.approve_source(&outcome, source_expiry).await.unwrap();
        let mut changed = executor.clone();
        changed.plan_digest[0] ^= 1;
        assert!(matches!(
            reader.watch_source(changed.clone()).await,
            Err(GrantError::Denied)
        ));
        assert!(matches!(
            access.approve_source(&changed, source_expiry).await,
            Err(GrantError::Denied)
        ));
        let mut changed = executor.clone();
        changed.caller = caller.caller.clone();
        assert!(matches!(reader.watch_source(changed).await, Err(GrantError::Denied)));

        Self {
            grants: [executor, caller, outcome],
            inventory,
            executor_revision: issued,
            source_expiry,
        }
    }

    /// Admit retained pins over fresh registry and configuration readers.
    /// Does not mint or reissue grants.
    pub(super) async fn reopen(&self, broker: &Broker, reader: &AttemptApprovals) -> Arc<plan::RecoveryOwners> {
        let js = broker.plan_reader().await;
        Arc::new(
            reader
                .watch_plan_sources(self.inventory.reopen(&js).await, &self.grants)
                .await
                .unwrap(),
        )
    }

    /// The replacement must lose executor authority without revoking
    /// the operator's read grant or the outcome writer's grant.
    pub(super) async fn revoke_executor(&self, broker: &Broker) {
        let [executor, caller, outcome] = &self.grants;
        let reader = AttemptApprovals::open(&broker.approval_reader().await, executor.tenant.clone())
            .await
            .unwrap();
        let owners = self.reopen(broker, &reader).await;
        let lease = owners.authorize_source(&executor.caller, &executor.key).await.unwrap();
        let access = AttemptApprovals::open(&broker.source_issuer().await, executor.tenant.clone())
            .await
            .unwrap();
        access.revoke_source(executor, self.executor_revision).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), lease.withdrawn())
            .await
            .unwrap();
        assert!(lease.require_live().is_err());
        assert!(matches!(
            reader.watch_source(executor.clone()).await,
            Err(GrantError::Revoked)
        ));
        assert!(matches!(
            access.approve_source(executor, self.source_expiry).await,
            Err(GrantError::Revoked)
        ));
        for pin in [caller, outcome] {
            owners.authorize_source(&pin.caller, &pin.key).await.unwrap();
        }
        let js = broker.plan_reader().await;
        assert!(matches!(
            reader
                .watch_plan_sources(self.inventory.reopen(&js).await, &self.grants)
                .await,
            Err(GrantError::Revoked)
        ));
    }
}
