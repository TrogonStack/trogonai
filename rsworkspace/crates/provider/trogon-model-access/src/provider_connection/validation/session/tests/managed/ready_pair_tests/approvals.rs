//! Independent broker identities for approval issuance and Session admission.

use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream::{Context, stream::Config};

use super::{Broker, ManagedSession, Routes};
use crate::provider_connection::validation::session::{
    APPROVAL_STREAM, ApprovedLaunch, ApprovedPrimaryAccess, AttemptApprovals, PrimaryAccessPins, ReadyLaunch,
    TenantAccount, approval_subjects, tests::AUTHORITY_LIFETIME,
};

pub(super) async fn provision(js: &Context, tenant: &TenantAccount) {
    js.create_stream(Config {
        name: APPROVAL_STREAM.into(),
        subjects: vec![approval_subjects(tenant)],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    })
    .await
    .unwrap();
}

fn expiry() -> u64 {
    u64::try_from(
        (SystemTime::now() + AUTHORITY_LIFETIME)
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

pub(super) struct Issued {
    launch: ReadyLaunch,
    primary: PrimaryAccessPins,
    execution_revision: u64,
    model_revision: u64,
}

impl Issued {
    pub(super) async fn new(broker: &Broker, session: &ManagedSession, routes: &Routes, model: &str) -> Self {
        let tenant = routes.tenant.clone();
        let execution = AttemptApprovals::open(&broker.launch_issuer().await, tenant.clone())
            .await
            .unwrap();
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
        let execution_revision = execution.approve_launch(&launch, expires).await.unwrap();
        let model_revision = models.approve_primary(&primary, expires).await.unwrap();
        Self {
            launch,
            primary,
            execution_revision,
            model_revision,
        }
    }

    pub(super) async fn read(&self, broker: &Broker) -> (ApprovedLaunch, ApprovedPrimaryAccess) {
        let reader = AttemptApprovals::open(&broker.approval_reader().await, self.launch.tenant.clone())
            .await
            .unwrap();
        let launch = reader.watch_launch(self.launch.clone()).await.unwrap();
        let primary = reader.watch_primary(self.primary.clone()).await.unwrap();
        assert!(!launch.live.same_channel(&primary.live));
        (launch, primary)
    }

    pub(super) async fn revoke_launch(&self, broker: &Broker) {
        let issuer = AttemptApprovals::open(&broker.launch_issuer().await, self.launch.tenant.clone())
            .await
            .unwrap();
        issuer
            .revoke_launch(&self.launch, self.execution_revision)
            .await
            .unwrap();
    }

    pub(super) async fn revoke_primary(&self, broker: &Broker) {
        let issuer = AttemptApprovals::open(&broker.primary_issuer().await, self.launch.tenant.clone())
            .await
            .unwrap();
        issuer.revoke_primary(&self.primary, self.model_revision).await.unwrap();
    }
}

mod tests;
