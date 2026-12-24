use serde_json::json;
use trogon_sandbox_contract::{
    ExactSandboxFreezeRequest, LeaseError, LeaseId, NativeHandleResponse, SandboxFreezeResponse, SandboxId,
};
use trogon_sandbox_protocol::{AuthorityHost, FreezeOutcome, Provider, ThawOutcome};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::tests::{TestResult, authority_provider, calls, created, mount, provider, request, status};

#[tokio::test]
async fn freeze_refuses_unconfirmed_states_and_settles_pause_conflicts() -> TestResult {
    let server = MockServer::start().await;
    let _create = created(&server).await;
    let p = authority_provider(&server)?;
    let id = LeaseId::new("freeze-edges");
    p.lease(&request()?, &id).await?;
    let held = p.held_leases().await?.remove(0);

    let missing = mount(&server, "GET", "/sandboxes/sbx1", ResponseTemplate::new(404)).await;
    assert_eq!(p.freeze(&held).await?, FreezeOutcome::Stale);
    drop(missing);

    let odd = mount(
        &server,
        "GET",
        "/sandboxes/sbx1",
        status(200, json!({"state": "snapshotting"})),
    )
    .await;
    assert!(p.freeze(&held).await.is_err());
    drop(odd);

    let _running = mount(
        &server,
        "GET",
        "/sandboxes/sbx1",
        status(200, json!({"state": "running"})),
    )
    .await;
    let conflict = mount(
        &server,
        "POST",
        "/sandboxes/sbx1/pause",
        status(409, json!({"code": 409, "message": "already paused"})),
    )
    .await;
    assert!(p.freeze(&held).await.is_err());
    drop(conflict);

    let rejected = mount(
        &server,
        "POST",
        "/sandboxes/sbx1/pause",
        status(400, json!({"code": 400, "message": "no"})),
    )
    .await;
    assert!(p.freeze(&held).await.is_err());
    drop(rejected);
    Ok(())
}

#[tokio::test]
async fn freeze_after_conflict_confirms_an_already_paused_sandbox() -> TestResult {
    let server = MockServer::start().await;
    let _create = created(&server).await;
    let p = authority_provider(&server)?;
    let id = LeaseId::new("freeze-conflict");
    p.lease(&request()?, &id).await?;
    let held = p.held_leases().await?.remove(0);
    let running = mount(
        &server,
        "GET",
        "/sandboxes/sbx1",
        status(200, json!({"state": "running"})),
    )
    .await;
    let _conflict = mount(
        &server,
        "POST",
        "/sandboxes/sbx1/pause",
        status(409, json!({"code": 409, "message": "already paused"})),
    )
    .await;
    assert!(p.freeze(&held).await.is_err());
    drop(running);
    // A manual pause is respected: the first read is running, the confirmation read is paused.
    let first = server
        .register_as_scoped(
            Mock::given(method("GET"))
                .and(path("/sandboxes/sbx1"))
                .respond_with(status(200, json!({"state": "running"})))
                .up_to_n_times(1),
        )
        .await;
    let _then_paused = mount(
        &server,
        "GET",
        "/sandboxes/sbx1",
        status(200, json!({"state": "paused"})),
    )
    .await;
    assert_eq!(p.freeze(&held).await?, FreezeOutcome::AlreadyPaused);
    drop(first);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_only_lease_refuses_freeze_and_thaw_reports_stale() -> TestResult {
    let server = MockServer::start().await;
    let _create = created(&server).await;
    let _unavailable = mount(&server, "DELETE", "/sandboxes/sbx1", ResponseTemplate::new(503)).await;
    let p = authority_provider(&server)?;
    let id = LeaseId::new("cleanup-only");
    p.lease(&request()?, &id).await?;
    let held = p.held_leases().await?.remove(0);
    assert!(p.cancel(&id).await.is_err());
    assert!(p.freeze(&held).await.is_err());
    let _present = mount(
        &server,
        "GET",
        "/sandboxes/sbx1",
        status(200, json!({"state": "running"})),
    )
    .await;
    assert_eq!(p.thaw(&held).await?, ThawOutcome::Stale);
    assert!(p.sandbox_for_lease(&id).await.is_none());
    assert!(matches!(
        p.native_handle_for_lease(&id).await,
        NativeHandleResponse::Denied(_)
    ));
    assert!(matches!(
        p.set_paused_for_lease(&id, true).await,
        SandboxFreezeResponse::Denied(LeaseError::LeaseNotFound { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn pause_and_resume_map_to_the_native_verbs() -> TestResult {
    let server = MockServer::start().await;
    let _create = created(&server).await;
    let pause = mount(&server, "POST", "/sandboxes/sbx1/pause", ResponseTemplate::new(204)).await;
    let connect = mount(
        &server,
        "POST",
        "/v2/sandboxes/sbx1/connect",
        status(200, json!({"sandboxID": "sbx1", "envdAccessToken": "new-tok"})),
    )
    .await;
    let p = provider(&server)?;
    let id = LeaseId::new("l1");
    p.lease(&request()?, &id).await?;
    assert!(matches!(
        p.set_paused_for_lease(&id, true).await,
        SandboxFreezeResponse::Done
    ));
    assert_eq!(calls(&pause).await, 1);
    assert!(matches!(
        p.set_paused_for_lease(&id, false).await,
        SandboxFreezeResponse::Done
    ));
    assert_eq!(calls(&connect).await, 1);
    assert!(matches!(
        p.set_paused_for_lease(&LeaseId::new("nope"), true).await,
        SandboxFreezeResponse::Denied(LeaseError::LeaseNotFound { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn pause_conflict_requires_confirmation_of_the_exact_sandbox() -> TestResult {
    let server = MockServer::start().await;
    let _create = created(&server).await;
    let conflict = mount(
        &server,
        "POST",
        "/sandboxes/sbx1/pause",
        status(409, json!({"code": 409, "message": "already paused"})),
    )
    .await;
    let p = provider(&server)?;
    let id = LeaseId::new("l1");
    p.lease(&request()?, &id).await?;
    for unconfirmed in [
        json!({"state": "paused", "sandboxID": "another-sandbox", "pauseMode": "full"}),
        json!({"state": "paused", "sandboxID": "sbx1", "pauseMode": "filesystem"}),
        json!({"state": "paused"}),
        json!({"sandboxID": "sbx1"}),
        json!({"state": "starting", "sandboxID": "sbx1"}),
    ] {
        let lookup = mount(&server, "GET", "/sandboxes/sbx1", status(200, unconfirmed)).await;
        assert!(matches!(
            p.set_paused_for_lease(&id, true).await,
            SandboxFreezeResponse::Denied(LeaseError::Backend { .. })
        ));
        assert_eq!(calls(&lookup).await, 1);
    }
    let paused = mount(
        &server,
        "GET",
        "/sandboxes/sbx1",
        status(
            200,
            json!({"sandboxID": "sbx1", "state": "paused", "pauseMode": "full"}),
        ),
    )
    .await;
    assert!(matches!(
        p.set_paused_for_lease(&id, true).await,
        SandboxFreezeResponse::Done
    ));
    drop(conflict);
    let _boom = mount(
        &server,
        "POST",
        "/sandboxes/sbx1/pause",
        status(500, json!({"code": 500, "message": "boom"})),
    )
    .await;
    assert!(matches!(
        p.set_paused_for_lease(&id, true).await,
        SandboxFreezeResponse::Denied(LeaseError::Backend { .. })
    ));
    assert_eq!(calls(&paused).await, 1, "only a conflict needs confirmation");
    Ok(())
}

#[tokio::test]
async fn interrupted_pause_only_resumes_a_completed_manual_pause_of_the_same_sandbox() -> TestResult {
    let server = MockServer::start().await;
    let _create = created(&server).await;
    let p = provider(&server)?;
    let id = LeaseId::new("settle-pause");
    p.lease(&request()?, &id).await?;
    let exact = ExactSandboxFreezeRequest {
        lease_id: id.clone(),
        sandbox_id: SandboxId::new("sbx1")?,
    };
    let full = mount(
        &server,
        "GET",
        "/sandboxes/sbx1",
        status(
            200,
            json!({"sandboxID": "sbx1", "state": "paused", "pauseMode": "full"}),
        ),
    )
    .await;
    let connect = mount(
        &server,
        "POST",
        "/v2/sandboxes/sbx1/connect",
        status(200, json!({"sandboxID": "sbx1", "envdAccessToken": "fresh"})),
    )
    .await;
    assert!(matches!(
        p.settle_interrupted_pause(&exact).await,
        SandboxFreezeResponse::Denied(_)
    ));
    let conflict = mount(&server, "POST", "/sandboxes/sbx1/pause", ResponseTemplate::new(409)).await;
    // An existing full snapshot satisfies the request but does not prove this worker caused it.
    assert_eq!(p.set_paused_for_lease(&id, true).await, SandboxFreezeResponse::Done);
    assert!(matches!(
        p.settle_interrupted_pause(&exact).await,
        SandboxFreezeResponse::Denied(_)
    ));
    assert_eq!(calls(&connect).await, 0);
    drop(conflict);
    let _pause = mount(&server, "POST", "/sandboxes/sbx1/pause", ResponseTemplate::new(204)).await;
    assert_eq!(p.set_paused_for_lease(&id, true).await, SandboxFreezeResponse::Done);
    let foreign = ExactSandboxFreezeRequest {
        sandbox_id: SandboxId::new("foreign")?,
        ..exact.clone()
    };
    assert!(matches!(
        p.settle_interrupted_pause(&foreign).await,
        SandboxFreezeResponse::Denied(_)
    ));
    assert_eq!(calls(&full).await, 3);
    assert_eq!(calls(&connect).await, 0);
    assert_eq!(p.settle_interrupted_pause(&exact).await, SandboxFreezeResponse::Done);
    assert_eq!(calls(&connect).await, 1);
    Ok(())
}
