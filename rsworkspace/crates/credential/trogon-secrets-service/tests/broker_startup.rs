#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use buffa::MessageField;
use nkeys::KeyPair;
use trogon_decider_runtime::{CommandExecution, EventDecodeOutcome, ReadFrom, ReadStreamRequest, StreamRead as _};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secrets_service::broker::admission::{NativeAdmission, UnavailableFacts};
use trogon_secrets_service::broker::codec::CustodyOperationEventEnvelope;
use trogon_secrets_service::broker::custody::ClaimCustodyOperation;
use trogon_secrets_service::broker::ports::{AdmissionContext, BrokerAdmission};
use trogon_secrets_service::broker::store::{BrokerStoreConfig, BrokerStores, custody_stream_id};
use trogon_secrets_service::broker_material::{CustodyRefreshLink, RefreshDispatchLink as _};
use trogon_secrets_service::{ConfigSetting, ReleaseCaller, ServiceArgs, ServiceConfig, ServiceConfigError};
use trogon_std::env::InMemoryEnv;
use trogon_std::fs::MemFs;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, CredentialOperationId, Digest, GrantedAuthority, InvocationId, ProjectResourceParent,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{
    CredentialRefreshRecoveryInputs, CredentialRefreshRef, CustodyOperationRef, RefreshRequestedScope,
    custody_operation_event,
};
use trogonai_credential_broker_proto::v1alpha1::{AcquireCredentialRequest, AcquisitionId, AcquisitionRef};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;

fn complete_env() -> InMemoryEnv {
    let env = InMemoryEnv::new();
    for (setting, value) in [
        (ConfigSetting::NatsUrl, "nats://nats.internal:4222"),
        (ConfigSetting::NatsTlsDisabled, "true"),
        (ConfigSetting::OpenBaoAddress, "https://openbao.internal:8200"),
        (ConfigSetting::OpenBaoMount, "secret"),
        (ConfigSetting::OpenBaoRoleId, "role"),
        (ConfigSetting::OpenBaoSecretIdFile, "/run/secrets/secret-id"),
        (ConfigSetting::OpenBaoChildTokenRole, "secrets-release"),
        (ConfigSetting::OpenBaoChildTokenPolicy, "secrets-release-read"),
        (ConfigSetting::TenantOwnersFile, "/etc/trogon/tenant-owners.toml"),
        (ConfigSetting::ReleasePoliciesFile, "/etc/trogon/release-policies.toml"),
        (ConfigSetting::XkeySeed, "env://FAKE_XKEY_SEED"),
        (ConfigSetting::AuditTenant, "acme"),
        (ConfigSetting::AuditProject, "platform"),
        (ConfigSetting::AuditInstance, "secrets-0"),
    ] {
        env.set(setting.env(), value);
    }
    env
}

fn resolve(env: &InMemoryEnv) -> Result<ServiceConfig, ServiceConfigError> {
    ServiceConfig::resolve(&ServiceArgs::default(), env, &MemFs::new())
}

#[test]
fn the_broker_is_disabled_by_default() {
    let config = resolve(&complete_env()).unwrap();
    assert!(!config.broker.enabled);
    assert!(config.broker.restore_nats.is_none());
}

#[test]
fn enabling_the_broker_requires_a_separate_restore_connection() {
    let env = complete_env();
    env.set(ConfigSetting::BrokerEnabled.env(), "true");
    assert!(matches!(
        resolve(&env),
        Err(ServiceConfigError::Missing {
            setting: ConfigSetting::BrokerRestoreNatsUrl
        })
    ));
}

#[test]
fn the_restore_connection_is_operator_configured() {
    let env = complete_env();
    env.set(ConfigSetting::BrokerEnabled.env(), "true");
    env.set(
        ConfigSetting::BrokerRestoreNatsUrl.env(),
        "nats://restore.internal:4222",
    );
    let config = resolve(&env).unwrap();
    assert!(config.broker.enabled);
    assert_eq!(
        config.broker.restore_nats.unwrap().servers,
        vec!["nats://restore.internal:4222"]
    );
}

#[tokio::test]
async fn the_native_admission_fails_closed_without_production_authority() {
    let tenant = KeyPair::new_account().public_key();
    let caller = ReleaseCaller::from_subject(&format!(
        "{tenant}.secrets.v1.service.connection-relay.SecretExchangeService.ResolveForRelease"
    ))
    .unwrap();
    let context = AdmissionContext::new(
        caller,
        AcquisitionRef {
            tenant_id: MessageField::some(NodeId {
                value: "tenant-node".to_owned(),
            }),
            resource_parent: MessageField::default(),
            acquisition_id: MessageField::some(AcquisitionId { sha256: vec![7; 32] }),
        },
        Digest {
            algorithm: "sha256".to_owned(),
            value: vec![8; 32],
        },
    );
    let request = AcquireCredentialRequest {
        invocation_id: MessageField::some(InvocationId {
            value: "invocation-1".to_owned(),
        }),
        correlation_id: MessageField::some(AuditCorrelationId {
            value: "audit-1".to_owned(),
        }),
        ..Default::default()
    };
    let admission = NativeAdmission::new(
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
    );
    assert!(admission.admit(&context, &request).await.is_err());
}

#[tokio::test]
async fn refresh_dispatch_links_through_the_protected_custody_store() {
    let server = JetStreamTestServer::start().await;
    let stores = BrokerStores::open(server.jetstream().await, BrokerStoreConfig::default())
        .await
        .expect("open stores");
    let project = ProjectResourceParent {
        project_id: ProjectId {
            value: "project".to_owned(),
        }
        .into(),
    };
    let operation = CustodyOperationRef {
        acquisition_ref: AcquisitionRef {
            tenant_id: NodeId {
                value: "tenant-node".to_owned(),
            }
            .into(),
            resource_parent: project.clone().into(),
            acquisition_id: AcquisitionId { sha256: vec![7; 32] }.into(),
        }
        .into(),
        credential_operation_id: CredentialOperationId {
            value: "custody-1".to_owned(),
        }
        .into(),
    };
    let stream_id = custody_stream_id(&operation).expect("custody stream id");
    let refresh = CredentialRefreshRef {
        resource_parent: project.into(),
        secret_ref: SecretRef {
            id: "token-set".to_owned(),
        }
        .into(),
        refresh_operation_id: CredentialOperationId {
            value: "refresh-1".to_owned(),
        }
        .into(),
        recovery_inputs: CredentialRefreshRecoveryInputs {
            original_store_version: 3,
            expected_bundle_generation: 1,
            fence: 7,
            requested_scope: RefreshRequestedScope { scopes: Vec::new() }.into(),
            granted_authority: GrantedAuthority::default().into(),
        }
        .into(),
    };
    let link = CustodyRefreshLink::new(stores.custody.clone());
    assert!(link.link(&operation, refresh.clone()).await.is_err());
    let claim = ClaimCustodyOperation {
        stream_id: stream_id.clone(),
        operation: operation.clone(),
        correlation_id: AuditCorrelationId {
            value: "audit-1".to_owned(),
        },
    };
    CommandExecution::new(&stores.custody, &claim)
        .execute()
        .await
        .expect("claim operation");

    link.link(&operation, refresh.clone())
        .await
        .expect("append refresh link");
    assert!(link.link(&operation, refresh.clone()).await.is_err());
    let conflict = CredentialRefreshRef {
        recovery_inputs: CredentialRefreshRecoveryInputs {
            original_store_version: 4,
            ..refresh.recovery_inputs.as_option().unwrap().clone()
        }
        .into(),
        ..refresh.clone()
    };
    assert!(link.link(&operation, conflict).await.is_err());
    let legacy = CredentialRefreshRef {
        refresh_operation_id: CredentialOperationId {
            value: "legacy-refresh".to_owned(),
        }
        .into(),
        recovery_inputs: MessageField::default(),
        ..refresh.clone()
    };
    link.link(&operation, legacy.clone()).await.expect("append legacy link");

    let history = stores
        .custody
        .read_stream(ReadStreamRequest {
            stream_id: stream_id.as_str(),
            from: ReadFrom::Beginning,
        })
        .await
        .expect("custody history");
    let [_, link, legacy_link] = history.events.as_slice() else {
        panic!("expected the claim and two links");
    };
    let EventDecodeOutcome::Decoded(event) = link.decode::<CustodyOperationEventEnvelope>().expect("decode link")
    else {
        panic!("expected the custody refresh event");
    };
    assert_eq!(event.0.operation.as_option(), Some(&operation));
    assert!(matches!(event.0.event, Some(custody_operation_event::Event::RefreshLinked(linked)) if *linked == refresh));
    let EventDecodeOutcome::Decoded(event) = legacy_link
        .decode::<CustodyOperationEventEnvelope>()
        .expect("decode legacy link")
    else {
        panic!("expected the legacy custody refresh event");
    };
    assert!(matches!(event.0.event, Some(custody_operation_event::Event::RefreshLinked(linked)) if *linked == legacy));
}
