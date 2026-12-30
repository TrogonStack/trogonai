//! Seed SessionStarted with a separate creator lease and drop its runtime
//! before the monitored writer attaches to existing storage.

use std::sync::Arc;

use async_nats::jetstream;
use buffa::Message as _;
use trogon_decider_nats::JetStreamStore;
use trogon_decider_runtime::CommandId;
use trogon_key_custody::session_invalidation::SessionHolderWatermark;
use trogon_nats::{DottedNatsToken, NatsConfig, NatsToken, connect_once_with_inbox_prefix};
use trogon_secrets_client::{SESSION_EVENTS_STORE, SessionLeaseClient, SessionLeaseClientConfig};
use trogon_session_plan::{ManagedPlanAdmission, RegisteredPlanDecoder};
use trogon_session_store::{
    LeasedSessionFactCodec, SessionRuntime, SessionStreamProfile, SessionSubjectResolver, wire,
};
use trogon_std::time::SystemClock;
use uuid::Uuid;

use super::plan::FixtureOwners;
use super::{SESSION_NAMESPACE, SNAPSHOTS, WAIT, creator_principal, session_key};

/// Uses the restricted storage principal for JetStream attach and a distinct
/// creator SessionLeaseClient for sealing. Never starts an execution attempt.
pub(super) async fn seed_session_started(
    creator_nats: &NatsConfig,
    creator_config: SessionLeaseClientConfig,
    storage_nats: &NatsConfig,
    owners: Arc<FixtureOwners>,
    command: &wire::CreateSession,
    holder: SessionHolderWatermark,
) {
    let watch = Arc::new(holder);
    let prefix = creator_config.inbox_prefix().expect("creator inbox");
    let creator_client = connect_once_with_inbox_prefix(creator_nats, creator_nats.auth.clone(), WAIT, &prefix)
        .await
        .expect("creator connect");
    let lease = SessionLeaseClient::new(creator_client, SystemClock, creator_config.clone(), watch);
    let codec = Arc::new(
        LeasedSessionFactCodec::new(lease, creator_config.tenant().as_str(), SESSION_EVENTS_STORE)
            .expect("creator leased codec"),
    );

    let storage = connect_once_with_inbox_prefix(
        storage_nats,
        storage_nats.auth.clone(),
        WAIT,
        &DottedNatsToken::new("_INBOX.storage").unwrap(),
    )
    .await
    .expect("storage connect for create");
    let js = jetstream::new(storage);
    let namespace = NatsToken::new(SESSION_NAMESPACE).unwrap();
    let profile = SessionStreamProfile::new(SESSION_EVENTS_STORE, namespace, 3).expect("session profile");
    let stream = js
        .get_stream(SESSION_EVENTS_STORE)
        .await
        .expect("SESSION_EVENTS stream");
    let snapshots = js.get_key_value(SNAPSHOTS).await.expect("SNAPSHOTS bucket");
    let store = Arc::new(
        JetStreamStore::builder(js, stream, snapshots).with_subject_resolver(SessionSubjectResolver::new(profile)),
    );
    let admission = Arc::new(
        ManagedPlanAdmission::new(RegisteredPlanDecoder::managed_primary_contract(), owners)
            .expect("managed admission"),
    );
    let runtime = SessionRuntime::new(store, admission, codec);
    runtime
        .create_session(
            &creator_principal(),
            &session_key(),
            CommandId::new(Uuid::new_v4()),
            &command.encode_to_vec(),
        )
        .await
        .expect("seed SessionStarted through creator leased codec");
}
