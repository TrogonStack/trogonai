//! Fixtures for exercising the registration deciders and admission view.

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

pub fn tenant_configuration(tenant: &str) -> pb::KeyBackendConfiguration {
    pb::KeyBackendConfiguration {
        owner: MessageField::some(pb::KeyBackendOwner {
            owner: Some(pb::key_backend_owner::Owner::Tenant(Box::new(NodeId {
                value: tenant.to_string(),
            }))),
        }),
        access: MessageField::some(openbao_access()),
    }
}

pub fn platform_configuration() -> pb::KeyBackendConfiguration {
    pb::KeyBackendConfiguration {
        owner: MessageField::some(pb::KeyBackendOwner {
            owner: Some(pb::key_backend_owner::Owner::Platform(Box::default())),
        }),
        access: MessageField::some(openbao_access()),
    }
}

pub fn openbao_access() -> pb::KeyBackendAccess {
    pb::KeyBackendAccess {
        provider: Some(pb::key_backend_access::Provider::OpenBaoTransit(Box::new(
            pb::OpenBaoTransitAccess {
                endpoint: MessageField::some(pb::OpenBaoEndpoint {
                    base_url: "https://openbao.example.com".to_string(),
                }),
                transit_mount: MessageField::some(pb::OpenBaoTransitMount {
                    value: "transit".to_string(),
                }),
                authentication: MessageField::some(pb::OpenBaoAuthentication {
                    method: Some(pb::open_bao_authentication::Method::Jwt(Box::new(
                        pb::OpenBaoJwtAuthentication {
                            role: MessageField::some(pb::OpenBaoAuthRole {
                                value: "key-custody".to_string(),
                            }),
                        },
                    ))),
                }),
                trust_roots: vec![pb::TrustRoot {
                    certificate: b"test-ca".to_vec(),
                }],
                namespace: MessageField::none(),
            },
        ))),
    }
}

pub fn connected_validation(revision: u64) -> pb::KeyBackendValidation {
    validation(revision, pb::key_backend_health::Status::Connected(Box::default()))
}

pub fn failed_validation(revision: u64) -> pb::KeyBackendValidation {
    validation(
        revision,
        pb::key_backend_health::Status::Failed(Box::new(pb::KeyBackendConnectionFailure {
            reason: pb::KeyBackendFailureReason::Unreachable.into(),
        })),
    )
}

fn validation(revision: u64, status: pb::key_backend_health::Status) -> pb::KeyBackendValidation {
    pb::KeyBackendValidation {
        receipt: MessageField::some(pb::KeyBackendValidationRef {
            validation_id: "validation-1".to_string(),
        }),
        revision: MessageField::some(pb::RegistrationRevision { value: revision }),
        observation: MessageField::some(pb::KeyBackendHealth {
            status: Some(status),
            observed_at: MessageField::some(Timestamp {
                seconds: 1_700_000_000,
                nanos: 0,
                ..Default::default()
            }),
            trust_expiry: MessageField::none(),
            latency: Vec::new(),
        }),
    }
}

pub fn openbao_locator() -> pb::ProviderKeyLocator {
    pb::ProviderKeyLocator {
        provider: Some(pb::provider_key_locator::Provider::OpenBaoTransit(Box::new(
            pb::OpenBaoTransitKeyLocator {
                key_path: MessageField::some(pb::OpenBaoTransitKeyPath {
                    value: "customer-key".to_string(),
                }),
            },
        ))),
    }
}

pub fn binding_validation() -> pb::KeyBindingValidationRef {
    pb::KeyBindingValidationRef {
        validation_id: "binding-validation-1".to_string(),
    }
}
