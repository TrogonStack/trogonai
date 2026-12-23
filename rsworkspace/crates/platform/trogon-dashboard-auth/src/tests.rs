use super::*;

fn oidc() -> AuthenticationMethod {
    AuthenticationMethod {
        id: "company".to_owned(),
        label: Some("Company SSO".to_owned()),
        mechanism: AuthenticationMechanism::Oidc(OidcSpec {
            issuer: "https://identity.example".to_owned(),
            client_id: "console".to_owned(),
            client_secret_ref: Some(SecretRef {
                kind: "Secret".to_owned(),
                name: "console-oidc".to_owned(),
                key: "client-secret".to_owned(),
            }),
            callback_path: DEFAULT_CALLBACK_PATH.to_owned(),
            scopes: vec!["openid".to_owned(), "profile".to_owned(), "email".to_owned()],
        }),
    }
}

fn gateway_auth(methods: Vec<AuthenticationMethod>) -> DashboardAuthentication {
    DashboardAuthentication {
        api_version: API_VERSION.to_owned(),
        kind: RESOURCE_KIND.to_owned(),
        metadata: Metadata {
            name: "console".to_owned(),
        },
        spec: DashboardAuthenticationSpec {
            public_origin: "https://console.example".to_owned(),
            session: SessionConfiguration {
                mode: SessionMode::Gateway(GatewaySessionSpec {
                    max_age_seconds: 28_800,
                    idle_timeout_seconds: 1_800,
                }),
            },
            methods,
        },
    }
}

#[test]
fn validates_direct_oidc_resource() {
    gateway_auth(vec![oidc()]).validate().unwrap();
}

#[test]
fn discovery_rejects_blank_labels_but_allows_absent_or_named_methods() {
    let mut auth = gateway_auth(vec![oidc()]);
    auth.validate().unwrap();
    auth.spec.methods[0].label = None;
    auth.validate().unwrap();
    for label in ["", "  "] {
        auth.spec.methods[0].label = Some(label.to_owned());
        assert_eq!(auth.validate(), Err(ValidationError::MethodLabel));
    }
}

#[test]
fn discovery_rejects_origins_that_normalize_away_paths() {
    let mut auth = gateway_auth(vec![oidc()]);
    for origin in [
        "https://console.example/team/..",
        "https://console.example/%2e",
        "https://console.example/",
    ] {
        auth.spec.public_origin = origin.to_owned();
        assert_eq!(auth.validate(), Err(ValidationError::PublicOrigin));
    }
}

#[test]
fn discovery_rejects_browser_dot_segments_in_callback_paths() {
    for path in [
        "/auth/%2e/callback",
        "/auth/%2E./callback",
        "/auth/.%2e",
        "/%2e%2E",
        "//other.example/login",
    ] {
        let mut method = oidc();
        let AuthenticationMechanism::Oidc(spec) = &mut method.mechanism else {
            panic!("expected oidc")
        };
        spec.callback_path = path.to_owned();
        assert_eq!(
            gateway_auth(vec![method]).validate(),
            Err(ValidationError::CallbackPath)
        );
    }
}

#[test]
fn discovery_preserves_registered_client_ids_verbatim() {
    for id in ["", "  ", "invalid\tclient", " dashboard client "] {
        let mut method = oidc();
        let AuthenticationMechanism::Oidc(spec) = &mut method.mechanism else {
            panic!("expected oidc")
        };
        spec.client_id = id.to_owned();
        let auth = gateway_auth(vec![method]);
        if id == " dashboard client " {
            assert_eq!(auth.validate(), Ok(()));
            let value = serde_json::to_value(auth.public_view()).unwrap();
            assert_eq!(value["spec"]["methods"][0]["spec"]["clientId"], id);
        } else {
            assert_eq!(auth.validate(), Err(ValidationError::ClientId));
        }
    }
}

#[test]
fn constructors_support_public_and_confidential_oidc_clients() {
    DashboardAuthentication::direct_oidc(
        "console",
        "default",
        OidcSpec {
            issuer: "https://identity.example".to_owned(),
            client_id: "console".to_owned(),
            client_secret_ref: None,
            callback_path: DEFAULT_CALLBACK_PATH.to_owned(),
            scopes: vec!["openid".to_owned()],
        },
        "https://console.example",
        GatewaySessionSpec {
            max_age_seconds: 3_600,
            idle_timeout_seconds: 900,
        },
    )
    .unwrap();
    DashboardAuthentication::direct_oidc(
        "board",
        "default",
        OidcSpec {
            issuer: "https://identity.example".to_owned(),
            client_id: "board".to_owned(),
            client_secret_ref: Some(SecretRef {
                kind: "Secret".to_owned(),
                name: "board-oidc".to_owned(),
                key: "client-secret".to_owned(),
            }),
            callback_path: DEFAULT_CALLBACK_PATH.to_owned(),
            scopes: vec!["openid".to_owned()],
        },
        "https://console.example",
        GatewaySessionSpec {
            max_age_seconds: 3_600,
            idle_timeout_seconds: 900,
        },
    )
    .unwrap();
}

#[test]
fn serializes_kind_and_spec_envelopes() {
    let value = serde_json::to_value(gateway_auth(vec![oidc()])).unwrap();
    assert_eq!(value["kind"], RESOURCE_KIND);
    assert_eq!(value["spec"]["methods"][0]["kind"], "oidc");
    assert_eq!(value["spec"]["methods"][0]["spec"]["clientId"], "console");
    assert_eq!(value["spec"]["session"]["kind"], "gateway");
}

#[test]
fn public_view_omits_secret_references() {
    let value = serde_json::to_value(gateway_auth(vec![oidc()]).public_view()).unwrap();
    assert_eq!(value["kind"], RESOURCE_KIND);
    assert_eq!(value["spec"]["methods"][0]["spec"]["clientId"], "console");
    assert!(value["spec"]["methods"][0]["spec"].get("clientSecretRef").is_none());
}

#[test]
fn rejects_insecure_public_origin() {
    let mut auth = gateway_auth(vec![oidc()]);
    auth.spec.public_origin = "http://dashboard.example".to_owned();
    assert_eq!(auth.validate(), Err(ValidationError::PublicOrigin));
    auth.spec.public_origin = "http://localhost:3000".to_owned();
    auth.validate().unwrap();
}

#[test]
fn rejects_unsafe_issuer_and_callback() {
    let mut auth = gateway_auth(vec![oidc()]);
    {
        let AuthenticationMechanism::Oidc(spec) = &mut auth.spec.methods[0].mechanism else {
            panic!("expected oidc")
        };
        spec.issuer = "https://user:secret@[::1]".to_owned();
    }
    assert_eq!(auth.validate(), Err(ValidationError::Issuer));
    {
        let AuthenticationMechanism::Oidc(spec) = &mut auth.spec.methods[0].mechanism else {
            panic!("expected oidc")
        };
        spec.issuer = "https://identity.example".to_owned();
        spec.callback_path = "/auth/../callback".to_owned();
    }
    assert_eq!(auth.validate(), Err(ValidationError::CallbackPath));
}

#[test]
fn rejects_http_loopback_issuer() {
    let mut auth = gateway_auth(vec![oidc()]);
    let AuthenticationMechanism::Oidc(spec) = &mut auth.spec.methods[0].mechanism else {
        panic!("expected oidc")
    };
    spec.issuer = "http://127.0.0.1:8080".to_owned();
    assert_eq!(auth.validate(), Err(ValidationError::Issuer));
}

#[test]
fn requires_gateway_session_for_oidc() {
    let mut auth = gateway_auth(vec![oidc()]);
    auth.spec.session.mode = SessionMode::External(ExternalSessionSpec {});
    assert_eq!(auth.validate(), Err(ValidationError::OidcRequiresGatewaySession));
}

#[test]
fn accepts_trusted_proxy_with_external_session() {
    let auth = DashboardAuthentication {
        api_version: API_VERSION.to_owned(),
        kind: RESOURCE_KIND.to_owned(),
        metadata: Metadata {
            name: "board".to_owned(),
        },
        spec: DashboardAuthenticationSpec {
            public_origin: "https://board.example".to_owned(),
            session: SessionConfiguration {
                mode: SessionMode::External(ExternalSessionSpec {}),
            },
            methods: vec![AuthenticationMethod {
                id: "envoy".to_owned(),
                label: None,
                mechanism: AuthenticationMechanism::TrustedProxy(TrustedProxySpec {
                    token: ProxyToken {
                        proof: ProxyProof::OidcJwt(OidcJwtSpec {
                            issuer: "https://identity.example".to_owned(),
                            audience: "board".to_owned(),
                            token_source: TokenSource::AuthorizationHeader,
                        }),
                    },
                }),
            }],
        },
    };
    auth.validate().unwrap();
}

#[test]
fn jwt_only_publishes_a_bearer_only_external_contract() {
    let auth = DashboardAuthentication::jwt_only(
        "console",
        "jwt",
        "https://identity.example",
        "console-api",
        "https://console.example",
    )
    .unwrap();
    let value = serde_json::to_value(auth.public_view()).unwrap();
    assert_eq!(value["spec"]["session"]["kind"], "external");
    assert_eq!(value["spec"]["methods"][0]["kind"], "jwt-only");
    assert_eq!(value["spec"]["methods"][0]["spec"]["audience"], "console-api");
}

#[test]
fn rejects_duplicate_method_ids_and_mixed_session_owners() {
    let mut auth = gateway_auth(vec![oidc(), oidc()]);
    assert_eq!(auth.validate(), Err(ValidationError::DuplicateMethodId));
    auth.spec.methods[1].id = "proxy".to_owned();
    auth.spec.methods[1].mechanism = AuthenticationMechanism::TrustedProxy(TrustedProxySpec {
        token: ProxyToken {
            proof: ProxyProof::OidcJwt(OidcJwtSpec {
                issuer: "https://identity.example".to_owned(),
                audience: "console".to_owned(),
                token_source: TokenSource::AuthorizationHeader,
            }),
        },
    });
    assert_eq!(
        auth.validate(),
        Err(ValidationError::TrustedProxyRequiresExternalSession)
    );

    auth.spec.session.mode = SessionMode::External(ExternalSessionSpec {});
    assert_eq!(auth.validate(), Err(ValidationError::OidcRequiresGatewaySession));
}
