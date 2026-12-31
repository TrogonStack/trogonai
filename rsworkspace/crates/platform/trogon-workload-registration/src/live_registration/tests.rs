#![allow(clippy::expect_used)]

use std::num::NonZeroU64;
use std::time::{Duration, SystemTime};

use buffa::{EnumValue, Message, MessageField};
use buffa_types::google::protobuf::Timestamp;
use ed25519_dalek::SigningKey;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{
    RegistrationBinding as WireBinding, RegistrationSnapshot, WorkloadRole as WireRole,
};

use super::*;
use crate::ProducerConfig;

const FENCE: NonZeroU64 = NonZeroU64::MIN;

fn live() -> LiveRegistration {
    LiveRegistration::new("acme", "tickets", "trogon.example", FENCE).expect("scope")
}

fn snapshot(now: SystemTime) -> RegistrationSnapshot {
    RegistrationSnapshot {
        tenant: "acme".into(),
        project: "tickets".into(),
        recovery_fence: FENCE.get(),
        registration_revision: 2,
        trust_revision: 3,
        issued_at: MessageField::some(Timestamp::from(now)),
        expires_at: MessageField::some(Timestamp::from(now + Duration::from_secs(30))),
        bindings: vec![WireBinding {
            spiffe_id: "spiffe://trogon.example/acme/agents/triage-7".into(),
            tenant: "acme".into(),
            project: "tickets".into(),
            role: EnumValue::from(WireRole::Agent),
            application_id: Some("triage-7".into()),
        }],
        approved_root_sha256: Vec::new(),
    }
}

#[test]
fn a_reader_finds_the_bucket_and_stream_the_producer_provisions() {
    let producer = ProducerConfig::new(
        "acme",
        "tickets",
        "trogon.example",
        FENCE,
        SigningKey::from_bytes(&[7; 32]).verifying_key(),
    )
    .expect("producer");
    let profile = StreamProfile::new(&producer);
    let live = live();
    assert_eq!(live.bucket(), profile.live_bucket());
    assert_eq!(format!("$KV.{}.{}", live.bucket(), live.key()), profile.live_subject());
    live.check_stream(&profile.live_config())
        .expect("the provisioned profile");
    let mut loose = profile.live_config();
    loose.deny_delete = false;
    assert!(live.check_stream(&loose).is_err());
}

#[test]
fn a_current_snapshot_of_the_scope_decodes_to_its_agents() {
    let now = SystemTime::now();
    let set = live().decode(&snapshot(now).encode_to_vec(), now).expect("snapshot");
    assert_eq!(set.registration_revision().get(), 2);
    assert_eq!(set.bindings().len(), 1);
    let binding = set.bindings().first().expect("one binding");
    assert_eq!(binding.role(), WorkloadRole::Agent);
    assert_eq!(binding.application_id().map(|id| id.as_str()), Some("triage-7"));
}

#[test]
fn a_snapshot_of_another_scope_or_an_expired_one_is_refused() {
    let now = SystemTime::now();
    let mut other_tenant = snapshot(now);
    other_tenant.tenant = "globex".into();
    let mut foreign_binding = snapshot(now);
    foreign_binding.bindings[0].spiffe_id = "spiffe://elsewhere.example/acme/agents/triage-7".into();
    for message in [other_tenant, foreign_binding] {
        assert!(matches!(
            live().decode(&message.encode_to_vec(), now),
            Err(RegistrationProjectionError::Scope)
        ));
    }
    assert!(matches!(
        live().decode(&snapshot(now).encode_to_vec(), now + Duration::from_secs(60)),
        Err(RegistrationProjectionError::Validity)
    ));
}

#[test]
fn gateway_registration_requires_a_scoped_workload_without_an_agent_identity() {
    let now = SystemTime::now();
    let mut message = snapshot(now);
    message.bindings[0].role = WireRole::WORKLOAD_ROLE_LLM_GATEWAY.into();
    message.bindings[0].spiffe_id = "spiffe://trogon.example/acme/llm-gateway".into();
    assert!(live().decode(&message.encode_to_vec(), now).is_err());
    message.bindings[0].application_id = None;
    let set = live()
        .decode(&message.encode_to_vec(), now)
        .expect("gateway registration");
    assert_eq!(set.bindings()[0].role(), WorkloadRole::LlmGateway);
    message.bindings[0].project = "other".into();
    assert!(live().decode(&message.encode_to_vec(), now).is_err());
}
