use super::*;

#[test]
fn personal_oauth_requires_the_same_authenticated_owner() {
    let owner = types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId {
                value: "alice".to_owned(),
            }
            .into(),
        }))),
    };
    let release = types::ConnectorReleaseRef::default();
    let request = control_v1::StartConnectRequest {
        owner: owner.clone().into(),
        parent: types::ProjectResourceParent {
            project_id: ProjectId {
                value: "project".to_owned(),
            }
            .into(),
        }
        .into(),
        target: control_v1::ConnectTarget {
            connector_release: release.clone().into(),
            method: Some(control_v1::connect_target::Method::Oauth(Box::default())),
        }
        .into(),
        ..Default::default()
    };
    let resolved = ResolvedStartConnect {
        owner,
        release,
        app: Default::default(),
        authority: Default::default(),
        redirect_uri: Default::default(),
        expected_issuer: Default::default(),
        response_issuer_required: false,
        discovery: None,
        resource: None,
        own_grant: None,
        browser: BrowserProof {
            state_nonce_id: Default::default(),
            state_signing_version: Default::default(),
            browser_binding_digest: Default::default(),
            initiator_binding: Default::default(),
        },
    };
    let prepare = |principal| {
        StartConnectPrerequisites::for_principal(
            &request,
            resolved.clone(),
            types::ConnectionId {
                value: "connection".to_owned(),
            },
            types::AuthorizationAttemptId {
                value: "attempt".to_owned(),
            },
            buffa_types::google::protobuf::Timestamp {
                seconds: 1,
                ..Default::default()
            },
            principal,
        )
    };
    assert!(prepare(Some("alice")).is_ok());
    assert!(matches!(prepare(Some("bob")), Err(ConsentError::OwnerKindNotEnabled)));
    assert!(matches!(prepare(None), Err(ConsentError::OwnerKindNotEnabled)));
}
