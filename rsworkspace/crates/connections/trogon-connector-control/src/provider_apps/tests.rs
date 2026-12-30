use super::*;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;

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
    ReserveApp(v1::ReserveProviderApp {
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
}

fn oauth_kind() -> v1::ProviderAppKind {
    v1::ProviderAppKind {
        kind: Some(v1::provider_app_kind::Kind::OauthClient(Box::new(v1::OAuthClientApp {
            client_id: "client".to_owned(),
            client_authentication_method:
                trogonai_proto::connections::types::v1alpha1::ClientAuthenticationMethod::ClientSecretBasic.into(),
            client_secret: trogonai_proto::secrets::v1alpha1::SecretRef {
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
    UpdateApp::Activate(v1::ActivateProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        kind: oauth_kind().into(),
        discovery: Default::default(),
        resource_parent: parent().into(),
    })
}

fn decide_event<C: Decider<State = ProviderAppState, Event = ProviderAppEvent>>(
    state: &ProviderAppState,
    command: &C,
) -> ProviderAppEvent {
    match C::decide(trogon_decider::Active::try_new(state).expect("active state"), command).expect("decide") {
        Decision::Events(events) => events.into_iter().next().expect("one event"),
        _ => panic!("unexpected act decision"),
    }
}

fn active_state() -> ProviderAppState {
    let state = ProviderAppState::default();
    let event = decide_event(&state, &reserve());
    let state = state.evolve(&event).expect("reserved");
    let event = decide_event(&state, &activate());
    state.evolve(&event).expect("activated")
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
    let disable = UpdateApp::Disable(v1::DisableProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    });
    let event = decide_event(&state, &disable);
    let state = state.evolve(&event).expect("disabled");
    let enable = UpdateApp::Enable(v1::EnableProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    });
    let event = decide_event(&state, &enable);
    let state = state.evolve(&event).expect("enabled");
    let rotate = UpdateApp::RotateCredential(v1::RotateProviderAppCredential {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        role: v1::ProviderAppCredentialRole::ClientSecret.into(),
        credential: trogonai_proto::secrets::v1alpha1::SecretRef {
            id: "rotated".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    });
    let event = decide_event(&state, &rotate);
    let state = state.evolve(&event).expect("rotated");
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
    let revoke = UpdateApp::Revoke(v1::RevokeProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        reason: v1::ProviderAppRevocationReason::IdentityAbandoned.into(),
        resource_parent: parent().into(),
    });
    let event = decide_event(&state, &revoke);
    let state = state.evolve(&event).expect("revoked");
    let cleanup = UpdateApp::RecordCleanup(v1::RecordProviderAppCleanup {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        step: v1::ProviderAppCleanupStep::CredentialsDestroyed.into(),
        outcome: trogonai_proto::connections::types::v1alpha1::EffectOutcome::Confirmed.into(),
        obligation: Default::default(),
        resource_parent: parent().into(),
    });
    let event = decide_event(&state, &cleanup);
    let state = state.evolve(&event).expect("cleanup");
    let app = state.present().expect("present app");
    assert_eq!(app.cleanup.len(), 1);
    let error =
        <UpdateApp as Decider>::decide(trogon_decider::Active::try_new(&state).expect("active state"), &cleanup)
            .expect_err("duplicate cleanup");
    assert_eq!(error, ProviderAppDecideError::CleanupAlreadyRecorded);
}

#[test]
fn codec_round_trips_reservation() {
    let event = decide_event(&ProviderAppState::default(), &reserve());
    let encoded = event.encode().expect("encode");
    let decoded =
        match ProviderAppEvent::decode(EventData::new(event.event_type().expect("type"), &encoded)).expect("decode") {
            EventDecodeOutcome::Decoded(decoded) => decoded,
            other => panic!("unexpected decode outcome: {other:?}"),
        };
    assert_eq!(decoded, event);
}
