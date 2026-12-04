use std::collections::BTreeMap;

use serde_json::{Value, json};
use trogon_sandbox_contract::{LeaseAttemptIdentity, ProviderCleanupResponse, SandboxTags, TenantId};
use trogon_sandbox_protocol::AttemptLedgerError;
use wiremock::matchers::{body_partial_json, method, path, query_param};
use wiremock::{Mock, MockGuard, ResponseTemplate};

use super::E2bProviderError;
use super::targeted_tests::{Rig, cleanup_request, epoch, identity, rig};
use super::tests::{TestResult, calls, created, mount, request, status};

/// The `metadata` filter a lookup for `attempt-1` of `lease-1` sends, once decoded from the query.
const METADATA_FILTER: &str = "trogon.attempt_id=attempt-1&trogon.lease_id=lease-1";

/// The `state` filter every lookup sends.
const STATES: &str = "running,paused";

fn attempt_metadata() -> Value {
    json!({"trogon.lease_id": "lease-1", "trogon.attempt_id": "attempt-1"})
}

/// Lists by the attempt's metadata, answering `first` once and `rest` after that.
async fn list(rig: &Rig, first: Value, rest: Value) -> (MockGuard, MockGuard) {
    let lookup = || {
        Mock::given(method("GET"))
            .and(path("/v2/sandboxes"))
            .and(query_param("metadata", METADATA_FILTER))
            .and(query_param("state", STATES))
    };
    let first = rig
        .server
        .register_as_scoped(
            lookup()
                .respond_with(status(200, first))
                .up_to_n_times(1)
                .with_priority(1),
        )
        .await;
    let rest = rig
        .server
        .register_as_scoped(lookup().respond_with(status(200, rest)).with_priority(2))
        .await;
    (first, rest)
}

/// How many sandbox lookups by the attempt's metadata reached E2B.
async fn lookups(rig: &Rig) -> Result<usize, Box<dyn std::error::Error>> {
    let requests = rig
        .server
        .received_requests()
        .await
        .ok_or("requests are not recorded")?;
    Ok(requests
        .iter()
        .filter(|request| {
            request.method.as_str() == "GET"
                && request.url.path() == "/v2/sandboxes"
                && request
                    .url
                    .query_pairs()
                    .any(|(key, value)| key == "metadata" && value == METADATA_FILTER)
                && request
                    .url
                    .query_pairs()
                    .any(|(key, value)| key == "state" && value == STATES)
        })
        .count())
}

async fn clean(
    rig: &Rig,
    identity: &LeaseAttemptIdentity,
) -> Result<ProviderCleanupResponse, Box<dyn std::error::Error>> {
    Ok(rig
        .provider
        .cleanup_targeted(&cleanup_request(identity.clone()), &TenantId::new("t")?)
        .await)
}

/// Starts the attempt and fails its create, so nothing is left behind.
async fn fail_create(rig: &Rig, identity: &LeaseAttemptIdentity) -> TestResult {
    let _create = mount(&rig.server, "POST", "/v2/sandboxes", ResponseTemplate::new(500)).await;
    let result = rig
        .provider
        .dispatch_targeted(&request()?, identity, &rig.context)
        .await;
    assert!(result.is_err());
    Ok(())
}

/// Starts the attempt in the ledger and allocates while the ledger file is moved away, so the sandbox is created but
/// its receipt cannot be recorded.
async fn allocate_without_receipt(rig: &Rig, identity: &LeaseAttemptIdentity) -> TestResult {
    let ledger = rig.directory.path().join("ledger.sqlite");
    let moved = rig.directory.path().join("ledger.moved");
    let request = request()?;
    let result = rig
        .ledger
        .dispatch(identity, &TenantId::new("t")?, || async {
            std::fs::rename(&ledger, &moved).map_err(AttemptLedgerError::PathUnavailable)?;
            let allocated = rig
                .provider
                .allocate_lease(&request, &identity.lease_id, Some(identity))
                .await;
            std::fs::rename(&moved, &ledger).map_err(AttemptLedgerError::PathUnavailable)?;
            allocated
        })
        .await;
    assert!(matches!(result, Err(E2bProviderError::Ledger(_))), "{result:?}");
    Ok(())
}

#[tokio::test]
async fn a_sandbox_whose_receipt_and_delete_both_failed_is_found_by_metadata_and_deleted() -> TestResult {
    let rig = rig().await?;
    let identity = identity("lease-1", epoch()?)?;
    let create = created(&rig.server).await;
    let failed_delete = mount(&rig.server, "DELETE", "/sandboxes/sbx1", ResponseTemplate::new(500)).await;
    allocate_without_receipt(&rig, &identity).await?;
    assert_eq!(calls(&create).await, 1);
    assert_eq!(calls(&failed_delete).await, 1);
    drop(failed_delete);

    let _list = list(
        &rig,
        json!([{"sandboxID": "sbx1", "metadata": attempt_metadata()}]),
        json!([]),
    )
    .await;
    let delete = mount(&rig.server, "DELETE", "/sandboxes/sbx1", ResponseTemplate::new(204)).await;
    let _gone = mount(&rig.server, "GET", "/sandboxes/sbx1", ResponseTemplate::new(404)).await;
    let response = clean(&rig, &identity).await?;
    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert_eq!(calls(&delete).await, 1);
    assert_eq!(lookups(&rig).await?, 2);
    assert!(rig.provider.sandbox_for_lease(&identity.lease_id).await.is_none());
    Ok(())
}

/// E2B created the sandbox under an id `SandboxId` rejects, so allocation could neither name nor delete it; the
/// cleanup deletes it by the listed id, escaped into the path.
#[tokio::test]
async fn a_listed_sandbox_the_protocol_cannot_name_is_deleted_by_its_raw_id() -> TestResult {
    let rig = rig().await?;
    let identity = identity("lease-1", epoch()?)?;
    let unnameable = "sbx\u{1}bad";
    let create = mount(
        &rig.server,
        "POST",
        "/v2/sandboxes",
        status(201, json!({"sandboxID": unnameable, "envdAccessToken": "envd-tok"})),
    )
    .await;
    let result = rig
        .provider
        .dispatch_targeted(&request()?, &identity, &rig.context)
        .await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(calls(&create).await, 1);

    let _list = list(
        &rig,
        json!([{"sandboxID": unnameable, "metadata": attempt_metadata()}]),
        json!([]),
    )
    .await;
    let delete = mount(
        &rig.server,
        "DELETE",
        "/sandboxes/sbx%01bad",
        ResponseTemplate::new(204),
    )
    .await;
    let gone = mount(&rig.server, "GET", "/sandboxes/sbx%01bad", ResponseTemplate::new(404)).await;
    let response = clean(&rig, &identity).await?;
    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert_eq!(calls(&delete).await, 1);
    assert_eq!(calls(&gone).await, 1);
    assert_eq!(lookups(&rig).await?, 2);
    Ok(())
}

#[tokio::test]
async fn an_attempt_that_failed_before_create_is_confirmed_once_nothing_is_listed() -> TestResult {
    let rig = rig().await?;
    let identity = identity("lease-1", epoch()?)?;
    let create = created(&rig.server).await;
    let mut request = request()?;
    request.tags = SandboxTags::new(BTreeMap::from([("trogon.anything".to_owned(), "reserved".to_owned())]))?;
    let result = rig.provider.dispatch_targeted(&request, &identity, &rig.context).await;
    assert!(result.is_err());
    assert_eq!(calls(&create).await, 0);

    let _list = list(&rig, json!([]), json!([])).await;
    let response = clean(&rig, &identity).await?;
    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert_eq!(lookups(&rig).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_listed_sandbox_whose_delete_keeps_failing_is_never_confirmed() -> TestResult {
    let rig = rig().await?;
    let identity = identity("lease-1", epoch()?)?;
    fail_create(&rig, &identity).await?;
    let match_ = json!([{"sandboxID": "sbx1", "metadata": attempt_metadata()}]);
    let _list = list(&rig, match_.clone(), match_).await;
    let delete = mount(&rig.server, "DELETE", "/sandboxes/sbx1", ResponseTemplate::new(500)).await;
    for _ in 0..2 {
        let response = clean(&rig, &identity).await?;
        assert!(
            matches!(response, ProviderCleanupResponse::Failed { .. }),
            "{response:?}"
        );
    }
    assert_eq!(calls(&delete).await, 2);
    assert_eq!(lookups(&rig).await?, 2);
    Ok(())
}

#[tokio::test]
async fn a_sandbox_still_listed_after_a_confirmed_delete_keeps_the_cleanup_failing() -> TestResult {
    let rig = rig().await?;
    let identity = identity("lease-1", epoch()?)?;
    fail_create(&rig, &identity).await?;
    let match_ = json!([{"sandboxID": "sbx1", "metadata": attempt_metadata()}]);
    let _list = list(&rig, match_.clone(), match_).await;
    let _delete = mount(&rig.server, "DELETE", "/sandboxes/sbx1", ResponseTemplate::new(204)).await;
    let _gone = mount(&rig.server, "GET", "/sandboxes/sbx1", ResponseTemplate::new(404)).await;
    let response = clean(&rig, &identity).await?;
    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_listed_sandbox_without_the_attempt_metadata_is_never_deleted() -> TestResult {
    let rig = rig().await?;
    let identity = identity("lease-1", epoch()?)?;
    fail_create(&rig, &identity).await?;
    let unrelated = json!([
        {"sandboxID": "other1", "metadata": {"trogon.lease_id": "lease-1", "trogon.attempt_id": "attempt-2"}},
        {"sandboxID": "other2"}
    ]);
    let _list = list(&rig, unrelated.clone(), unrelated).await;
    let delete = mount(&rig.server, "DELETE", "/sandboxes/other1", ResponseTemplate::new(204)).await;
    let response = clean(&rig, &identity).await?;
    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert_eq!(calls(&delete).await, 0);
    Ok(())
}

#[tokio::test]
async fn a_dispatched_create_carries_the_lease_and_attempt_metadata() -> TestResult {
    let rig = rig().await?;
    let identity = identity("lease-1", epoch()?)?;
    let mut request = request()?;
    request.tags = SandboxTags::new(BTreeMap::from([("team".to_owned(), "x".to_owned())]))?;
    let create = rig
        .server
        .register_as_scoped(
            Mock::given(method("POST"))
                .and(path("/v2/sandboxes"))
                .and(body_partial_json(json!({
                    "metadata": {"team": "x", "trogon.lease_id": "lease-1", "trogon.attempt_id": "attempt-1"}
                })))
                .respond_with(status(201, json!({"sandboxID": "sbx1", "envdAccessToken": "envd-tok"}))),
        )
        .await;
    let receipt = rig
        .provider
        .dispatch_targeted(&request, &identity, &rig.context)
        .await?;
    assert_eq!(receipt.sandbox_id.as_str(), "sbx1");
    assert_eq!(calls(&create).await, 1);
    Ok(())
}
