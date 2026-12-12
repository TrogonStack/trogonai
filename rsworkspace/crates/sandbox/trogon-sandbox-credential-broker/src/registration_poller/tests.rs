#![allow(clippy::expect_used)]

use std::num::NonZeroU64;
use std::time::{Duration, SystemTime};

use async_nats::HeaderMap;
use buffa::{EnumValue, Message, MessageField};
use buffa_types::google::protobuf::Timestamp;
use serde_json::json;
use spiffe::SpiffeId;
use trogon_nats::test_support::TlsJetStreamCluster;
use trogon_nats::{NatsToken, connect_once};
use trogon_workload_registration::{RegistrationScope, ScopeName, StreamProfile};
use trogonai_proto::platform::workload_identity::v1alpha1::{
    RegistrationBinding as WireBinding, RegistrationSnapshot, WorkloadRole as WireRole,
};

use super::*;
use crate::workload_registrations::AgentRegistration;

const TRUST_DOMAIN: &str = "trogon.test";
const TRIAGE_ID: &str = "spiffe://trogon.test/acme/agents/triage-7";
const FENCE: NonZeroU64 = NonZeroU64::MIN;

fn snapshot(revision: u64, agent: &str) -> Vec<u8> {
    let now = SystemTime::now();
    RegistrationSnapshot {
        tenant: "acme".into(),
        project: "tickets".into(),
        recovery_fence: FENCE.get(),
        registration_revision: revision,
        trust_revision: 1,
        issued_at: MessageField::some(Timestamp::from(now)),
        expires_at: MessageField::some(Timestamp::from(now + Duration::from_secs(120))),
        bindings: vec![WireBinding {
            spiffe_id: TRIAGE_ID.into(),
            tenant: "acme".into(),
            project: "tickets".into(),
            role: EnumValue::from(WireRole::Agent),
            application_id: Some(agent.into()),
        }],
        approved_root_sha256: Vec::new(),
    }
    .encode_to_vec()
}

#[tokio::test]
async fn the_poller_follows_puts_and_withdraws_on_a_delete_marker_or_rollback() {
    let writer = NatsToken::new("registration-writer").expect("writer name");
    let cluster = TlsJetStreamCluster::start(&[(writer.clone(), json!({"publish": [">"], "subscribe": [">"]}))]).await;
    let config = cluster.config(&writer).expect("writer certificate");
    let client = connect_once(&config, config.auth.clone(), Duration::from_secs(5))
        .await
        .expect("connect to the cluster");
    let jetstream = jetstream::new(client);

    let live = LiveRegistration::new("acme", "tickets", TRUST_DOMAIN, FENCE).expect("scope");
    let registrations = WorkloadRegistrations::new();
    let mut poller = RegistrationPoller::new(jetstream.clone(), live.clone(), registrations.clone());
    assert!(matches!(poller.refresh().await, Err(RegistrationPollError::Bucket(_))));

    let scope = RegistrationScope::new(
        ScopeName::new("acme").expect("tenant"),
        ScopeName::new("tickets").expect("project"),
        TRUST_DOMAIN,
    )
    .expect("scope");
    let profile = StreamProfile::for_scope(&scope, FENCE);
    jetstream
        .create_stream(profile.live_config())
        .await
        .expect("live stream");
    let subject = profile.live_subject();
    let id = SpiffeId::new(TRIAGE_ID).expect("agent id");
    let registered = |agent| registrations.agent(&id, "acme", agent, SystemTime::now());

    jetstream
        .publish(subject.clone(), snapshot(1, "triage-7").into())
        .await
        .expect("publish")
        .await
        .expect("ack");
    poller.refresh().await.expect("first snapshot");
    assert_eq!(registered("triage-7"), AgentRegistration::Registered);

    jetstream
        .publish(subject.clone(), snapshot(2, "billing-2").into())
        .await
        .expect("publish")
        .await
        .expect("ack");
    poller.refresh().await.expect("newer snapshot");
    assert_eq!(registered("triage-7"), AgentRegistration::Unregistered);
    assert_eq!(registered("billing-2"), AgentRegistration::Registered);

    jetstream
        .publish(subject.clone(), snapshot(1, "triage-7").into())
        .await
        .expect("publish")
        .await
        .expect("ack");
    assert!(matches!(poller.refresh().await, Err(RegistrationPollError::Rollback)));
    assert_eq!(registered("triage-7"), AgentRegistration::Unregistered);
    assert_eq!(registered("billing-2"), AgentRegistration::Unregistered);

    jetstream
        .publish(subject.clone(), snapshot(3, "triage-7").into())
        .await
        .expect("publish")
        .await
        .expect("ack");
    poller.refresh().await.expect("a newer snapshot restores the scope");
    assert_eq!(registered("triage-7"), AgentRegistration::Registered);

    let mut headers = HeaderMap::new();
    headers.insert("KV-Operation", "DEL");
    jetstream
        .publish_with_headers(subject, headers, Vec::new().into())
        .await
        .expect("publish")
        .await
        .expect("ack");
    assert!(matches!(poller.refresh().await, Err(RegistrationPollError::Removed)));
    assert_eq!(registered("triage-7"), AgentRegistration::Unregistered);
}
