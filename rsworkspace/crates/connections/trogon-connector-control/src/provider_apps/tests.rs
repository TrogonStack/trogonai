use super::*;
use trogon_decider::DecisionError;
use trogon_decider_testing::evaluate_decision;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

fn parent() -> types::ProviderAppParent {
    types::ProviderAppParent {
        scope: Some(types::provider_app_parent::Scope::Project(Box::new(
            types::ProjectResourceParent {
                project_id: ProjectId {
                    value: "project".to_owned(),
                }
                .into(),
            },
        ))),
    }
}

fn reserve() -> ReserveApp {
    ReserveApp::try_from(v1::ReserveProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        origin: v1::ProviderAppOrigin::CustomerSupplied.into(),
        connector_id: types::ConnectorId {
            value: "linear".to_owned(),
        }
        .into(),
        issuer: types::Issuer {
            value: "https://login.example.invalid".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    })
    .expect("valid command")
}

fn oauth_kind() -> v1::ProviderAppKind {
    v1::ProviderAppKind {
        kind: Some(v1::provider_app_kind::Kind::OauthClient(Box::new(v1::OAuthClientApp {
            client_id: "client".to_owned(),
            client_authentication_method:
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ClientAuthenticationMethod::ClientSecretBasic.into(),
            client_secret: trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef {
                id: "secret".to_owned(),
            }
            .into(),
            issuer: types::Issuer {
                value: "https://login.example.invalid".to_owned(),
            }
            .into(),
            ..Default::default()
        }))),
    }
}

fn activate() -> UpdateApp {
    UpdateApp::try_from(v1::ActivateProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        kind: oauth_kind().into(),
        discovery: Default::default(),
        resource_parent: parent().into(),
    })
    .expect("valid command")
}

fn active_state() -> ProviderAppState {
    let (state, _) = evaluate_decision(ProviderAppState::default(), &reserve()).expect("reserved");
    let (state, _) = evaluate_decision(state, &activate()).expect("activated");
    state
}

#[test]
fn reserves_and_activates_an_app() {
    let state = active_state();
    let app = state.present().expect("present app");
    assert_eq!(app.lifecycle.to_i32(), v1::ProviderAppLifecycle::Active as i32);
    assert!(app.kind.is_set());
}

#[test]
fn disable_enable_and_rotate_keep_identity() {
    let state = active_state();
    let disable = UpdateApp::try_from(v1::DisableProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    })
    .expect("valid command");
    let (state, _) = evaluate_decision(state, &disable).expect("disabled");
    let enable = UpdateApp::try_from(v1::EnableProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    })
    .expect("valid command");
    let (state, _) = evaluate_decision(state, &enable).expect("enabled");
    let rotate = UpdateApp::try_from(v1::RotateProviderAppCredential {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        role: v1::ProviderAppCredentialRole::ClientSecret.into(),
        credential: trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef {
            id: "rotated".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    })
    .expect("valid command");
    let (state, _) = evaluate_decision(state, &rotate).expect("rotated");
    let app = state.present().expect("present app");
    let Some(v1::provider_app_kind::Kind::OauthClient(client)) = app.kind.as_option().and_then(|k| k.kind.as_ref())
    else {
        panic!("expected oauth client");
    };
    assert_eq!(client.client_secret.as_option().map(|r| r.id.as_str()), Some("rotated"));
}

#[test]
fn revokes_and_records_cleanup_once() {
    let state = active_state();
    let revoke = UpdateApp::try_from(v1::RevokeProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        reason: v1::ProviderAppRevocationReason::IdentityAbandoned.into(),
        resource_parent: parent().into(),
    })
    .expect("valid command");
    let (state, _) = evaluate_decision(state, &revoke).expect("revoked");
    let cleanup = UpdateApp::try_from(v1::RecordProviderAppCleanup {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        step: v1::ProviderAppCleanupStep::CredentialsDestroyed.into(),
        outcome: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::EffectOutcome::Confirmed
            .into(),
        obligation: Default::default(),
        resource_parent: parent().into(),
    })
    .expect("valid command");
    let (state, _) = evaluate_decision(state, &cleanup).expect("cleanup");
    let app = state.present().expect("present app");
    assert_eq!(app.cleanup.len(), 1);
    assert!(matches!(
        evaluate_decision(state, &cleanup),
        Err(DecisionError::Rejected(ProviderAppDecideError::CleanupAlreadyRecorded))
    ));
}

#[test]
fn codec_round_trips_reservation() {
    let (_, events) = evaluate_decision(ProviderAppState::default(), &reserve()).expect("reserve app");
    let [event]: [_; 1] = events.into_vec().try_into().expect("one reservation event");
    let encoded = event.encode().expect("encode");
    let decoded =
        ProviderAppEvent::decode(EventData::new(event.event_type().expect("type"), &encoded)).expect("decode");
    assert_eq!(decoded, Some(event));
}

#[test]
fn missing_registration_kind_is_rejected_on_command_and_invalid_on_replay() {
    let (pending, _) = evaluate_decision(ProviderAppState::default(), &reserve()).expect("reserved");
    assert!(matches!(
        UpdateApp::try_from(v1::ActivateProviderApp::default()),
        Err(ProviderAppDecideError::MissingKind)
    ));
    let event = ProviderAppEvent(v1::ProviderAppEvent {
        event: Some(v1::provider_app_event::Event::Activated(Box::default())),
    });
    assert!(matches!(
        pending.evolve(&event),
        Err(ProviderAppEvolveError::Invalid(_))
    ));
}
