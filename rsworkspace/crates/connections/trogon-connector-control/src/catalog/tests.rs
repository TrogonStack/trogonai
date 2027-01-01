use super::*;
use buffa::MessageField;
use trogon_decider::DecisionError;
use trogon_decider_testing::evaluate_decision;
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;

fn digest(bytes: &[u8]) -> types::Digest {
    types::Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(bytes).to_vec(),
    }
}

fn definition() -> v1::ConnectorDefinition {
    v1::ConnectorDefinition {
        authentication_methods: vec![v1::AuthenticationMethod::OauthAuthorizationCode.into()],
        credential_roles: vec![v1::CredentialRoleDefinition {
            role: types::CredentialRoleName {
                value: "access".to_owned(),
            }
            .into(),
            kind: v1::CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: v1::AuthenticationMethod::OauthAuthorizationCode.into(),
        }],
        egress_hosts: vec![
            trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost {
                host: "api.example.invalid".to_owned(),
                port: 443,
            },
        ],
        ..Default::default()
    }
}

fn file_import_definition(method: types::HttpMethod) -> v1::ConnectorDefinition {
    let upstream = trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost {
        host: "api.example.invalid".to_owned(),
        port: 443,
    };
    let destination = v1::ApiDestination {
        id: MessageField::some(types::ApiDestinationId {
            value: "api".to_owned(),
        }),
        upstream: MessageField::some(upstream.clone()),
        default_for_authentication: true,
        authentication: Some(v1::__buffa::oneof::api_destination::Authentication::Anonymous(
            Box::default(),
        )),
        file_import_rules: MessageField::some(types::HttpRequestRestrictions {
            rules: vec![types::HttpRequestRule {
                host: MessageField::some(upstream),
                methods: vec![method.into()],
                path_prefix: "/api/".to_owned(),
            }],
        }),
    };
    let proxy = v1::ProxyProfile {
        api_destinations: vec![destination],
        ..Default::default()
    };
    v1::ConnectorDefinition {
        proxy: MessageField::some(proxy),
        ..Default::default()
    }
}

#[test]
fn file_import_rules_require_a_declared_get_only_destination() {
    assert_eq!(
        validate_file_import_rules(&file_import_definition(types::HttpMethod::Get)),
        Ok(())
    );
    assert!(matches!(
        validate_file_import_rules(&file_import_definition(types::HttpMethod::Post)),
        Err(ConnectorReleaseDecideError::InvalidDefinition(_))
    ));

    let mut definition = file_import_definition(types::HttpMethod::Get);
    let destination = definition
        .proxy
        .as_option_mut()
        .and_then(|proxy| proxy.api_destinations.first_mut())
        .unwrap();
    destination.file_import_rules = MessageField::some(types::HttpRequestRestrictions {
        rules: vec![types::HttpRequestRule {
            host: MessageField::some(EgressHost {
                host: "evil.example.invalid".to_owned(),
                port: 443,
            }),
            methods: vec![types::HttpMethod::Get.into()],
            path_prefix: "/api/".to_owned(),
        }],
    });
    assert!(matches!(
        validate_file_import_rules(&definition),
        Err(ConnectorReleaseDecideError::InvalidDefinition(_))
    ));
}

fn publish() -> PublishRelease {
    let definition = definition();
    let definition_bytes = definition.encode_to_vec();
    PublishRelease::try_from(v1::PublishConnectorRelease {
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        definition: definition.into(),
        definition_digest: digest(&definition_bytes).into(),
        definition_bytes,
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "linear".to_owned(),
            }
            .into(),
        }
        .into(),
    })
    .expect("valid command")
}

#[test]
fn publishes_and_folds_a_release() {
    let command = publish();
    let (state, _) = evaluate_decision(ReleaseState::default(), &command).expect("publish release");
    let release = state.present().expect("present release");
    assert_eq!(
        release.standing.to_i32(),
        v1::ConnectorReleaseStanding::Published as i32
    );
    assert_eq!(release.definition_bytes, command.0.definition_bytes);
}

#[test]
fn rejects_a_digest_over_different_bytes() {
    let mut command = publish().0;
    command.definition_digest = digest(b"other").into();
    assert!(matches!(
        PublishRelease::try_from(command),
        Err(ConnectorReleaseDecideError::DigestMismatch)
    ));
}

#[test]
fn deprecates_then_blocks_a_release() {
    let publish = publish();
    let (state, _) = evaluate_decision(ReleaseState::default(), &publish).expect("publish release");
    let definition = state.present().expect("published").definition_bytes.as_ptr();
    let deprecate = DeprecateRelease::try_from(v1::DeprecateConnectorRelease {
        release_id: publish.0.release_id.clone(),
        notice: v1::DeprecationNotice {
            reason: v1::ConnectorReleaseDeprecationReason::Superseded.into(),
            successor: Default::default(),
            sunset_at: Default::default(),
        }
        .into(),
        resource_parent: publish.0.resource_parent.clone(),
    })
    .expect("valid command");
    let (state, _) = evaluate_decision(state, &deprecate).expect("deprecate release");
    assert_eq!(
        state.present().expect("deprecated").definition_bytes.as_ptr(),
        definition
    );
    let block = BlockRelease::try_from(v1::BlockConnectorRelease {
        release_id: publish.0.release_id,
        reason: v1::ConnectorReleaseBlockReason::Defect.into(),
        resource_parent: publish.0.resource_parent,
    })
    .expect("valid command");
    let (state, _) = evaluate_decision(state, &block).expect("block release");
    let release = state.present().expect("present release");
    assert_eq!(release.definition_bytes.as_ptr(), definition);
    assert_eq!(release.standing.to_i32(), v1::ConnectorReleaseStanding::Blocked as i32);
    assert!(release.deprecation.is_set());
    assert_eq!(
        release.block_reason.map(|reason| reason.to_i32()),
        Some(v1::ConnectorReleaseBlockReason::Defect as i32)
    );
    assert!(matches!(
        evaluate_decision(state, &block),
        Err(DecisionError::Terminal {
            reason: ConnectorReleaseTerminalReason::Blocked,
            ..
        })
    ));
}

#[test]
fn refuses_standing_changes_for_a_different_release_identity() {
    let publish = publish();
    let (state, _) = evaluate_decision(ReleaseState::default(), &publish).expect("publish release");
    let block = BlockRelease::try_from(v1::BlockConnectorRelease {
        release_id: publish.0.release_id.clone(),
        reason: v1::ConnectorReleaseBlockReason::Defect.into(),
        resource_parent: publish.0.resource_parent.clone(),
    })
    .expect("valid command");
    let (_, events) = evaluate_decision(state.clone(), &block).expect("block release");
    let [event]: [_; 1] = events.into_vec().try_into().expect("one block event");
    let v1::connector_release_event::Event::Blocked(mut blocked) = event.0.event.expect("event") else {
        panic!("expected block event");
    };
    for (parent, id) in [
        (
            types::ConnectorReleaseParent {
                connector_id: types::ConnectorId { value: "other".into() }.into(),
            }
            .into(),
            publish.0.release_id.clone(),
        ),
        (
            publish.0.resource_parent.clone(),
            types::ConnectorReleaseId { value: "v2".into() }.into(),
        ),
    ] {
        let block = BlockRelease::try_from(v1::BlockConnectorRelease {
            resource_parent: parent,
            release_id: id,
            reason: block.0.reason,
        })
        .expect("foreign release");
        assert!(matches!(
            evaluate_decision(state.clone(), &block),
            Err(DecisionError::Rejected(ConnectorReleaseDecideError::IdentityMismatch))
        ));
        blocked.resource_parent = block.0.resource_parent.clone();
        blocked.release_id = block.0.release_id.clone();
        assert_eq!(
            state.clone().evolve(&ReleaseEvent(v1::ConnectorReleaseEvent {
                event: Some(v1::connector_release_event::Event::Blocked(blocked.clone())),
            })),
            Err(ConnectorReleaseEvolveError::IdentityMismatch)
        );
    }
}

#[test]
fn codec_round_trips_each_event() {
    let publish = publish();
    let (_, events) = evaluate_decision(ReleaseState::default(), &publish).expect("publish release");
    let [event]: [_; 1] = events.into_vec().try_into().expect("one publish event");
    let encoded = event.encode().expect("encode");
    let decoded = ReleaseEvent::decode(EventData::new(event.event_type().expect("type"), &encoded)).expect("decode");
    assert_eq!(decoded, Some(event));
}
