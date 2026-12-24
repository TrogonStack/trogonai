mod dispatch;
pub(super) mod harness;

use super::*;

use super::ApprovedPrimaryAccess as Policy;

fn invocation() -> PrimaryInvocation<'static> {
    PrimaryInvocation {
        id: Uuid::new_v4(),
        body: br#"{"model":"gpt-4.1-2025-04-14","stream":true,"input":"test","store":false,"max_output_tokens":4096}"#,
    }
}

pub(super) async fn check_grants(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    custody: &SessionCustody,
    model: &str,
    revoke: impl Future<Output = ()>,
) {
    let issue = async |policy: &Policy| {
        routes
            .issue_primary(
                &session.history.runtime,
                &session.history.caller,
                &session.history.key,
                "attempt",
                &session.digest,
                policy,
            )
            .await
    };
    let (model_owner, live) = watch::channel(true);
    let mut policy = Policy {
        tenant: routes.tenant.clone(),
        key: session.history.key.clone(),
        attempt: "attempt".into(),
        driver: session.driver.clone(),
        plan_digest: session.digest.value.as_slice().try_into().unwrap(),
        model: model.to_owned(),
        audience: NatsToken::new("model-access").unwrap(),
        reader: SubjectPrincipal::from_tokens("person", "other").unwrap(),
        live,
        deadline: Instant::now() + AUTHORITY_LIFETIME,
    };
    assert!(matches!(issue(&policy).await, Err(GrantError::Denied)));
    policy.reader = session.history.caller.clone();
    policy.plan_digest[0] ^= 1;
    assert!(matches!(issue(&policy).await, Err(GrantError::Denied)));
    policy.plan_digest[0] ^= 1;
    policy.driver.version = Some("other".into());
    assert!(matches!(issue(&policy).await, Err(GrantError::Denied)));
    policy.driver = session.driver.clone();
    policy.deadline = Instant::now();
    assert!(matches!(issue(&policy).await, Err(GrantError::Expired)));
    policy.deadline = Instant::now() + AUTHORITY_LIFETIME;

    let grant = issue(&policy).await.unwrap();
    if policy.model == bedrock::MODEL {
        let wrong_profile = invocation();
        let proof = session
            .supervisor
            .prove_primary(grant.ticket(), policy.audience(), &wrong_profile)
            .await
            .unwrap();
        assert!(matches!(
            grant.admit(&wrong_profile, &proof).await,
            Err(GrantError::Request)
        ));
        let id = grant.primary_invocation_id("same-grant").unwrap();
        // A signed body for the other Bedrock API cannot spend this grant.
        let mut other_api = policy.driver.clone();
        other_api.driver_id = Some(
            if plan::invokes_model(&policy.driver) {
                "converse"
            } else {
                "invoke-model"
            }
            .into(),
        );
        let foreign = plan::bedrock_wire(&other_api, "test").1;
        let foreign = PrimaryInvocation { id, body: &foreign };
        let proof = session
            .supervisor
            .prove_primary(grant.ticket(), policy.audience(), &foreign)
            .await
            .unwrap();
        assert!(matches!(grant.admit(&foreign, &proof).await, Err(GrantError::Request)));
        let body = plan::bedrock_wire(&policy.driver, "different").1;
        let changed = PrimaryInvocation { id, body: &body };
        let proof = session
            .supervisor
            .prove_primary(grant.ticket(), policy.audience(), &changed)
            .await
            .unwrap();
        assert!(matches!(grant.admit(&changed, &proof).await, Err(GrantError::Denied)));
        custody.assert_only_validation();
        harness::check_backend(session, routes, &policy, custody).await;
        // Provider grants are capped, and the checks above can outlast the first one.
        let grant = issue(&policy).await.unwrap();
        let body = plan::bedrock_wire(&policy.driver, "test").1;
        let request = PrimaryInvocation { id, body: &body };
        let proof = session
            .supervisor
            .prove_primary(grant.ticket(), policy.audience(), &request)
            .await
            .unwrap();
        revoke.await;
        assert!(matches!(
            grant.admit(&request, &proof).await,
            Err(GrantError::Route(SessionRouteError::Route))
        ));
        assert!(matches!(
            issue(&policy).await,
            Err(GrantError::Route(SessionRouteError::Route))
        ));
        return;
    }
    let other = issue(&policy).await.unwrap();
    assert!(matches!(
        grant.primary_invocation_id("no-input"),
        Err(GrantError::Denied)
    ));
    let unrecorded = invocation();
    let unrecorded_proof = session
        .supervisor
        .prove_primary(grant.ticket(), policy.audience(), &unrecorded)
        .await
        .unwrap();
    assert!(matches!(
        grant.admit(&unrecorded, &unrecorded_proof).await,
        Err(GrantError::Denied)
    ));
    custody.assert_only_validation();
    let request = PrimaryInvocation {
        id: grant.primary_invocation_id("same-grant").unwrap(),
        ..invocation()
    };
    let wrong_audience = NatsToken::new("another-service").unwrap();
    assert!(matches!(
        session
            .supervisor
            .prove_primary(grant.ticket(), &wrong_audience, &request)
            .await,
        Err(GrantError::Proof)
    ));
    let proof = session
        .supervisor
        .prove_primary(grant.ticket(), policy.audience(), &request)
        .await
        .unwrap();
    assert!(matches!(
        other
            .dispatch_using(&request, &proof, custody.client(), async {
                panic!("invalid proof reached preflight")
            })
            .await,
        Err(DispatchError::Admission(GrantError::Proof))
    ));

    // The same JSON value with different bytes is a different signed request.
    let reformatted = PrimaryInvocation {
        id: request.id,
        body: br#"{"model":"gpt-4.1-2025-04-14", "stream":true,"input":"test","store":false,"max_output_tokens":4096}"#,
    };
    assert!(matches!(
        grant.admit(&reformatted, &proof).await,
        Err(GrantError::Proof)
    ));
    assert!(matches!(
        grant.admit(&invocation(), &proof).await,
        Err(GrantError::Proof)
    ));
    let wrong_model = PrimaryInvocation {
        id: request.id,
        body: br#"{"model":"other","stream":true,"input":"test","store":false,"max_output_tokens":4096}"#,
    };
    let wrong_proof = session
        .supervisor
        .prove_primary(grant.ticket(), policy.audience(), &wrong_model)
        .await
        .unwrap();
    assert!(matches!(
        grant.admit(&wrong_model, &wrong_proof).await,
        Err(GrantError::Request)
    ));

    // A signed request cannot raise the host limit or spend the invocation on refusal.
    let oversized = PrimaryInvocation {
        id: request.id,
        body: br#"{"model":"gpt-4.1-2025-04-14","stream":true,"input":"test","store":false,"max_output_tokens":4097}"#,
    };
    let signed = session
        .supervisor
        .prove_primary(grant.ticket(), policy.audience(), &oversized)
        .await
        .unwrap();
    assert!(matches!(
        grant
            .dispatch_using(&oversized, &signed, custody.client(), async {
                panic!("invalid output budget reached preflight")
            })
            .await,
        Err(DispatchError::Admission(GrantError::Request))
    ));

    // Even a valid signature cannot substitute different user text for the
    // recorded input. Refusal leaves the authorized invocation unconsumed.
    let substituted = PrimaryInvocation {
        id: request.id,
        body: br#"{"model":"gpt-4.1-2025-04-14","stream":true,"input":"different","store":false,"max_output_tokens":4096}"#,
    };
    let signed = session
        .supervisor
        .prove_primary(grant.ticket(), policy.audience(), &substituted)
        .await
        .unwrap();
    assert!(matches!(
        grant.admit(&substituted, &signed).await,
        Err(GrantError::Denied)
    ));
    custody.assert_only_validation();

    let results = tokio::join!(grant.admit(&request, &proof), grant.admit(&request, &proof));
    assert!(matches!(
        results,
        (Ok(()), Err(GrantError::Replay)) | (Err(GrantError::Replay), Ok(()))
    ));

    // Both proofs are valid for their own tickets. Only one grant may claim the operation.
    let shared = PrimaryInvocation {
        id: grant.primary_invocation_id("cross-grant").unwrap(),
        ..invocation()
    };
    let first = session
        .supervisor
        .prove_primary(grant.ticket(), policy.audience(), &shared)
        .await
        .unwrap();
    let second = session
        .supervisor
        .prove_primary(other.ticket(), policy.audience(), &shared)
        .await
        .unwrap();
    let results = tokio::join!(grant.admit(&shared, &first), other.admit(&shared, &second));
    assert!(matches!(
        results,
        (Ok(()), Err(GrantError::Replay)) | (Err(GrantError::Replay), Ok(()))
    ));

    let replacement = issue(&policy).await.unwrap();
    let proof = session
        .supervisor
        .prove_primary(replacement.ticket(), policy.audience(), &shared)
        .await
        .unwrap();
    assert!(matches!(
        replacement
            .dispatch_using(&shared, &proof, custody.client(), async {
                panic!("replacement grant replay reached preflight")
            })
            .await,
        Err(DispatchError::Admission(GrantError::Replay))
    ));
    custody.assert_only_validation();

    let request = invocation();
    let proof = session
        .supervisor
        .prove_primary(other.ticket(), policy.audience(), &request)
        .await
        .unwrap();
    other.revoke();
    assert!(matches!(
        other
            .dispatch_using(&request, &proof, custody.client(), async {
                panic!("revoked grant reached preflight")
            })
            .await,
        Err(DispatchError::Admission(GrantError::Revoked))
    ));

    // Withdraw each retained lease independently after proof generation.
    for live in [&model_owner, &session.launch_owner] {
        let grant = issue(&policy).await.unwrap();
        let request = invocation();
        let proof = session
            .supervisor
            .prove_primary(grant.ticket(), policy.audience(), &request)
            .await
            .unwrap();
        live.send_replace(false);
        let result = grant.admit(&request, &proof).await;
        live.send_replace(true);
        assert!(matches!(result, Err(GrantError::Revoked)));
        assert!(matches!(grant.admit(&request, &proof).await, Err(GrantError::Revoked)));
    }

    custody.assert_only_validation();
    harness::check_backend(session, routes, &policy, custody).await;
    dispatch::check_dispatch(session, routes, &policy, &model_owner, custody).await;
    // The dispatch scenarios withdrew the previous policy lease. Issue a
    // fresh grant so this assertion isolates revocation of the connection.
    let grant = issue(&policy).await.unwrap();
    let request = PrimaryInvocation {
        id: grant.primary_invocation_id("connection-revocation").unwrap(),
        ..invocation()
    };
    let proof = session
        .supervisor
        .prove_primary(grant.ticket(), policy.audience(), &request)
        .await
        .unwrap();
    let releases = custody.audit.releases().len();
    let denials = custody.audit.denials().len();
    revoke.await;
    assert!(matches!(
        grant
            .dispatch_using(&request, &proof, custody.client(), async {
                panic!("revoked provider reached preflight")
            })
            .await,
        Err(DispatchError::Admission(GrantError::Route(SessionRouteError::Route)))
    ));
    assert_eq!(custody.audit.releases().len(), releases);
    assert_eq!(custody.audit.denials().len(), denials);
    assert!(matches!(grant.admit(&request, &proof).await, Err(GrantError::Revoked)));
    assert!(matches!(
        issue(&policy).await,
        Err(GrantError::Route(SessionRouteError::Route))
    ));
}
