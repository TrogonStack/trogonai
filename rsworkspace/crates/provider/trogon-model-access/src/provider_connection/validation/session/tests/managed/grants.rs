mod dispatch;
pub(super) mod harness;
mod key_custody;
mod rows;

use super::{ApprovedPrimaryAccess as Policy, provider_wire::ProviderWire, *};

fn invocation() -> PrimaryInvocation<'static> {
    PrimaryInvocation {
        id: Uuid::new_v4(),
        body: br#"{"model":"gpt-4.1-2025-04-14","stream":true,"input":"test","store":false,"max_output_tokens":4096}"#,
    }
}

/// Current approval for the session's own reader, driver and plan.
pub(super) fn approve(session: &ManagedSession, routes: &Routes, model: &str) -> (watch::Sender<bool>, Policy) {
    let (owner, live) = watch::channel(true);
    let policy = Policy {
        tenant: routes.tenant.clone(),
        key: session.history.key.clone(),
        attempt: "attempt".into(),
        driver: session.driver.clone(),
        plan_digest: session.digest.value.as_slice().try_into().unwrap(),
        model: model.to_owned(),
        audience: NatsToken::new("model-access").unwrap(),
        reader: session.history.caller.clone(),
        live,
        deadline: Instant::now() + AUTHORITY_LIFETIME,
    };
    (owner, policy)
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
    let (model_owner, mut policy) = approve(session, routes, model);
    policy.reader = SubjectPrincipal::from_tokens("person", "other").unwrap();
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

    let row = ProviderWire::for_driver(&policy.driver);
    if row.0 != Endpoint::OpenAi {
        rows::check(session, routes, &policy, &model_owner, custody, revoke).await;
        return;
    }
    let grant = issue(&policy).await.unwrap();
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
    key_custody::check(session, routes, &policy, custody).await;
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
