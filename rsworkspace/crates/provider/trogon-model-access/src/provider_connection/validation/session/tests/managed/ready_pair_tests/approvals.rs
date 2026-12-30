//! Independent broker identities for approval issuance and Session admission.

use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream::Context;

use super::{Broker, ManagedSession, Routes, grants::harness::turn};
use crate::provider_connection::validation::session::{
    ApprovedLaunch, ApprovedPrimaryAccess, AttemptApprovals, ManagedTurnDriveParts, PrimaryAccessPins, ReadyLaunch,
    TenantAccount, TurnAccessPins, approval_stream_config, managed_turn_pins, tests::AUTHORITY_LIFETIME,
};

pub(super) async fn provision(js: &Context, tenant: &TenantAccount) {
    js.create_stream(approval_stream_config(tenant)).await.unwrap();
}

pub(super) fn expiry() -> u64 {
    u64::try_from(
        (SystemTime::now() + AUTHORITY_LIFETIME)
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

impl Broker {
    pub(in super::super) async fn revoke_attempt_launch(&self, launch: &ReadyLaunch, revision: u64) {
        let issuer = AttemptApprovals::open(&self.launch_issuer().await, launch.tenant.clone())
            .await
            .unwrap();
        issuer.revoke_launch(launch, revision).await.unwrap();
    }

    pub(in super::super::super) async fn approve_attempt_launch(&self, launch: ReadyLaunch) -> (ApprovedLaunch, u64) {
        let issuer = AttemptApprovals::open(&self.launch_issuer().await, launch.tenant.clone())
            .await
            .unwrap();
        let reader = AttemptApprovals::open(&self.approval_reader().await, launch.tenant.clone())
            .await
            .unwrap();
        let revision = issuer.approve_launch(&launch, expiry()).await.unwrap();
        (reader.watch_launch(launch).await.unwrap(), revision)
    }
}

pub(super) struct Issued {
    pub(super) sources: Option<super::source_owners::SourceOwners>,
    launch: ReadyLaunch,
    primary: PrimaryAccessPins,
    execution_revision: u64,
    model_revision: u64,
}

impl Issued {
    pub(super) async fn new(broker: &Broker, session: &ManagedSession, routes: &Routes, model: &str) -> Self {
        let tenant = routes.tenant.clone();
        let models = AttemptApprovals::open(&broker.primary_issuer().await, tenant.clone())
            .await
            .unwrap();
        let expires = expiry();
        let launch = routes.launches.launch.clone();
        let primary = PrimaryAccessPins {
            tenant,
            key: session.history.key.clone(),
            attempt: launch.attempt.clone(),
            reader: session.history.caller.clone(),
            audience: trogon_nats::NatsToken::new("model-access").unwrap(),
            plan_digest: session.digest.value.as_slice().try_into().unwrap(),
            model: model.to_owned(),
            driver: session.driver.clone(),
        };
        let execution_revision = session.launch_revision.expect("launch approved before Ready");
        let model_revision = models.approve_primary(&primary, expires).await.unwrap();
        let sources = if broker.leases.is_some() {
            Some(super::source_owners::SourceOwners::issue(broker, session, routes).await)
        } else {
            None
        };
        Self {
            sources,
            launch,
            primary,
            execution_revision,
            model_revision,
        }
    }

    pub(super) fn primary_pins(&self) -> PrimaryAccessPins {
        self.primary.clone()
    }

    pub(super) async fn read(&self, broker: &Broker) -> (ApprovedLaunch, ApprovedPrimaryAccess) {
        let reader = AttemptApprovals::open(&broker.approval_reader().await, self.launch.tenant.clone())
            .await
            .unwrap();
        let (launch, primary) = reader
            .watch_worker(self.launch.clone(), self.primary.clone())
            .await
            .unwrap();
        assert!(!launch.live.same_channel(&primary.live));
        assert!(*launch.live.borrow());
        assert!(*primary.live.borrow());
        (launch, primary)
    }

    pub(super) async fn revoke_launch(&self, broker: &Broker) {
        broker
            .revoke_attempt_launch(&self.launch, self.execution_revision)
            .await;
    }

    pub(super) async fn revoke_primary(&self, broker: &Broker) {
        let issuer = AttemptApprovals::open(&broker.primary_issuer().await, self.launch.tenant.clone())
            .await
            .unwrap();
        issuer.revoke_primary(&self.primary, self.model_revision).await.unwrap();
    }
}

mod tests;

pub(super) async fn approve_exact_turn(
    broker: &Broker,
    session: &ManagedSession,
    routes: &Routes,
    route: &crate::provider_connection::validation::session::VerifiedReadyRoute,
    turn_id: uuid::Uuid,
    prompt: &str,
) {
    let actor = turn::caller(session, routes);
    let pins = managed_turn_pins(ManagedTurnDriveParts {
        actor: &actor,
        outcome_writer: session.history.owners.inventory.outcome_writer(),
        key: session.history.key.clone(),
        plan_digest: *route.identity().plan_digest(),
        execution_attempt_id: &route.launch().attempt,
        started_digest: route.launch().start_digest,
        request_id: turn_id,
        prompt_text: prompt,
    })
    .unwrap();
    let issuer = AttemptApprovals::open(&broker.turn_issuer().await, routes.tenant.clone())
        .await
        .unwrap();
    issuer
        .approve_turn(
            &TurnAccessPins {
                tenant: routes.tenant.clone(),
                pins,
            },
            expiry(),
        )
        .await
        .unwrap();
}
