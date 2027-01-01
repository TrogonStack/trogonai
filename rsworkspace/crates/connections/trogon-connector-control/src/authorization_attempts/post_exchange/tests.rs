#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;

use super::*;

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".to_owned(),
        }
        .into(),
    }
}

fn role(value: &str) -> types::CredentialRoleName {
    types::CredentialRoleName {
        value: value.to_owned(),
    }
}

fn scope(value: &str) -> types::ProviderScope {
    types::ProviderScope {
        value: value.to_owned(),
    }
}

fn release_ref() -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: vec![3; 32],
        }
        .into(),
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "connector".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn app() -> types::ProviderAppRef {
    types::ProviderAppRef {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent()))),
        }
        .into(),
    }
}

fn owner() -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId {
                value: "person".to_owned(),
            }
            .into(),
        }))),
    }
}

fn authorization_target(own_grant: Option<attempts_v1::OwnGrantAuthorization>) -> attempts_v1::AuthorizationTarget {
    attempts_v1::AuthorizationTarget {
        connection_id: types::ConnectionId {
            value: "connection".to_owned(),
        }
        .into(),
        owner: owner().into(),
        connector_release: release_ref().into(),
        provider_app: app().into(),
        reconnect: None.into(),
        resource_parent: parent().into(),
        own_grant: own_grant.into(),
    }
}

fn request() -> attempts_v1::AuthorizationRequest {
    attempts_v1::AuthorizationRequest {
        authority: attempts_v1::RequestedAuthority {
            required_scopes: vec![scope("read")],
            optional_scopes: Vec::new(),
        }
        .into(),
        resource: None.into(),
        redirect_uri: attempts_v1::RedirectUri {
            value: "https://console.example.invalid/oauth/callback".to_owned(),
        }
        .into(),
        expected_issuer: types::Issuer {
            value: "https://issuer.example.invalid".to_owned(),
        }
        .into(),
        response_issuer_required: false,
        discovery: None.into(),
    }
}

fn own_grant_release(actor_required: bool) -> ConnectorRelease {
    let actor = actor_required.then(catalog_v1::ExchangeActorProfile::default);
    let definition = catalog_v1::ConnectorDefinition {
        authentication_methods: vec![
            catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into(),
            catalog_v1::AuthenticationMethod::UserExchange.into(),
        ],
        oauth: catalog_v1::OAuthProfile {
            endpoints: Some(catalog_v1::o_auth_profile::Endpoints::Declared(Box::new(
                catalog_v1::OAuthEndpoints {
                    issuer: types::Issuer {
                        value: "https://issuer.example.invalid".to_owned(),
                    }
                    .into(),
                    authorization_url: Some("https://issuer.example.invalid/authorize".to_owned()),
                    exchange_url: "https://issuer.example.invalid/token".to_owned(),
                    revocation_url: None,
                },
            ))),
            pkce: catalog_v1::PkceRequirement::S256.into(),
            client_authentication_methods: vec![types::ClientAuthenticationMethod::ClientSecretBasic.into()],
            scope_separator: catalog_v1::ScopeSeparator::Space.into(),
            scope_normalization: catalog_v1::ScopeNormalization::Exact.into(),
            required_scopes: vec![scope("read")],
            optional_scopes: Vec::new(),
            scope_omission: catalog_v1::ScopeOmission::GrantEqualsRequest.into(),
            ..Default::default()
        }
        .into(),
        credential_roles: vec![
            catalog_v1::CredentialRoleDefinition {
                role: role("source").into(),
                kind: catalog_v1::CredentialRoleKind::OauthTokenSet.into(),
                authentication_method: catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into(),
            },
            catalog_v1::CredentialRoleDefinition {
                role: role("access").into(),
                kind: catalog_v1::CredentialRoleKind::OauthTokenSet.into(),
                authentication_method: catalog_v1::AuthenticationMethod::UserExchange.into(),
            },
        ],
        egress_hosts: vec![EgressHost {
            host: "issuer.example.invalid".to_owned(),
            port: 443,
        }],
        identity_probe: catalog_v1::IdentityProbe {
            subject_kind: types::ProviderSubjectKind::User.into(),
            fields: vec![catalog_v1::IdentityProbeField {
                response_field: "/id".to_owned(),
                attribute: catalog_v1::ProviderAccountAttribute::AccountId.into(),
            }],
            request: Some(catalog_v1::identity_probe::Request::HttpGet(Box::new(
                catalog_v1::IdentityHttpGet {
                    host: EgressHost {
                        host: "issuer.example.invalid".to_owned(),
                        port: 443,
                    }
                    .into(),
                    path: "/user".to_owned(),
                },
            ))),
        }
        .into(),
        revocation: catalog_v1::RevocationSupport::Unsupported.into(),
        uninstall: catalog_v1::UninstallSignal::None.into(),
        webhook_capable: false,
        user_exchange: catalog_v1::UserExchangeProfile {
            protocol: Some(catalog_v1::user_exchange_profile::Protocol::TokenExchange(Box::new(
                catalog_v1::Rfc8693Grant { actor: actor.into() },
            ))),
            subject_source: Some(catalog_v1::user_exchange_profile::SubjectSource::OwnGrantRole(
                Box::new(role("source")),
            )),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    ConnectorRelease {
        release_id: release_ref().release_id,
        definition: definition.into(),
        definition_digest: release_ref().definition_digest,
        definition_bytes: vec![1],
        standing: catalog_v1::ConnectorReleaseStanding::Published.into(),
        resource_parent: release_ref().resource_parent,
        ..Default::default()
    }
}

fn own_grant(actor_app_ref: Option<types::ProviderAppRef>) -> attempts_v1::OwnGrantAuthorization {
    attempts_v1::OwnGrantAuthorization {
        source_role: role("source").into(),
        actor_app_ref: actor_app_ref.into(),
    }
}

#[test]
fn own_grant_activation_resolves_release_roles_and_configuration() {
    let release = own_grant_release(false);
    let target = authorization_target(Some(own_grant(None)));
    let reviewed = review_release(&release, &target, &request()).expect("reviewed own grant");

    assert_eq!(reviewed.role, role("access"));
    assert_eq!(reviewed.source_role, Some(role("source")));

    let configuration = build_configuration(&reviewed, &target, &request())
        .expect("configuration")
        .configuration
        .into_option()
        .expect("configuration value");
    let authentication = configuration
        .authentication
        .as_option()
        .and_then(|authentication| authentication.method.as_ref())
        .expect("authentication");
    assert!(matches!(
        authentication,
        connections_v1::authentication::Method::UserExchange(exchange)
            if matches!(
                exchange.subject_source,
                Some(connections_v1::user_exchange_grant::SubjectSource::OwnGrant(_))
            )
    ));

    let live = SecretRef { id: "c".repeat(43) };
    let bindings = build_bindings(&reviewed, &live, None).expect("bindings");
    assert_eq!(bindings.len(), 2);
    assert_eq!(bindings[0].role.as_option(), Some(&role("source")));
    assert_eq!(bindings[1].role.as_option(), Some(&role("access")));
    assert!(
        bindings
            .iter()
            .all(|binding| binding.secret_ref.as_option() == Some(&live))
    );
}

#[test]
fn own_grant_activation_enforces_the_reviewed_actor_pin() {
    let release = own_grant_release(true);
    let actor = app();
    let target = authorization_target(Some(own_grant(Some(actor.clone()))));
    let reviewed = review_release(&release, &target, &request()).expect("reviewed actor");
    let configuration = build_configuration(&reviewed, &target, &request())
        .expect("configuration")
        .configuration
        .into_option()
        .expect("configuration value");
    let Some(connections_v1::authentication::Method::UserExchange(exchange)) = configuration
        .authentication
        .as_option()
        .and_then(|authentication| authentication.method.as_ref())
    else {
        panic!("expected user exchange");
    };
    assert_eq!(exchange.actor_app_ref.as_option(), Some(&actor));

    let missing_actor = authorization_target(Some(own_grant(None)));
    assert!(matches!(
        review_release(&release, &missing_actor, &request()),
        Err(PostExchangeError::Blocked(_))
    ));
}
