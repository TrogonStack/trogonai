//! A targeted cleanup of an attempt whose allocation never recorded a receipt: the sandbox is found by its lease and
//! attempt labels, deleted, and confirmed only once the labelled list comes back empty.

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use support::*;
use tempfile::TempDir;
use trogon_sandbox_contract::{ProviderCleanupResponse, TenantId};
use trogon_sandbox_daytona_worker::DaytonaWorkerProvider;
use trogon_sandbox_protocol::Provider;

const WORKER: &str = "daytona-worker-1";
const LEASE: &str = "l1";
const ATTEMPT: &str = "attempt-a";

struct Rig {
    fake: Fake,
    provider: DaytonaWorkerProvider,
    _directory: TempDir,
}

impl Rig {
    /// A worker whose sandbox is made but goes to `error` before it starts, so the dispatch fails after the create.
    async fn failing_prepare() -> Result<Self, Boxed> {
        let fake = Fake::with_sandbox().await?;
        fake.json("GET", &sandbox_route(), 200, record("error"));
        let directory = tempfile::tempdir()?;
        let provider = fake.provider()?;
        provider.configure_dispatch_ledger(open_ledger(&directory.path().join("ledger.sqlite3"), WORKER)?)?;
        Ok(Self {
            fake,
            provider,
            _directory: directory,
        })
    }

    /// Dispatches the attempt and expects it to fail, leaving no receipt.
    async fn dispatch_fails(&self) -> TestResult {
        let dispatched = within(
            self.provider
                .lease_dispatch(&targeted_dispatch(LEASE, WORKER, ATTEMPT)?),
        )
        .await?;
        assert!(dispatched.is_err(), "{dispatched:?}");
        Ok(())
    }

    async fn cleanup(&self) -> Result<ProviderCleanupResponse, Boxed> {
        within(
            self.provider
                .cleanup_dispatch(&targeted_cleanup(LEASE, WORKER, ATTEMPT)?, None),
        )
        .await
    }

    /// Answers the labelled list with `pages`, in order, repeating the last one.
    fn lists(&self, pages: Vec<Value>) {
        self.fake.script(
            "GET",
            "/sandbox",
            pages.into_iter().map(|page| Reply::json(200, page)).collect(),
        );
    }

    fn lists_made(&self) -> usize {
        self.fake.count("GET", "/sandbox")
    }

    fn deletes(&self) -> usize {
        self.fake.count("DELETE", &sandbox_route())
    }
}

/// The labels the worker puts on the attempt's sandbox.
fn owner_labels() -> Value {
    json!({"trogon.lease_id": LEASE, "trogon.attempt_id": ATTEMPT})
}

/// One list page holding `SANDBOX` with `labels`.
fn page_with(labels: Value) -> Value {
    json!({
        "items": [{"id": SANDBOX, "state": "error", "desiredState": "started", "labels": labels}],
        "nextCursor": null,
    })
}

fn empty_page() -> Value {
    json!({"items": [], "nextCursor": null})
}

fn cleaned(response: &ProviderCleanupResponse) -> bool {
    matches!(response, ProviderCleanupResponse::Cleaned { .. })
}

#[tokio::test]
async fn a_sandbox_left_by_a_failed_prepare_and_delete_is_found_by_its_labels_and_deleted() -> TestResult {
    let rig = Rig::failing_prepare().await?;
    rig.fake.script(
        "DELETE",
        &sandbox_route(),
        vec![
            Reply::json(500, json!({"message": "boom"})),
            Reply::json(200, json!({})),
        ],
    );
    rig.dispatch_fails().await?;
    assert_eq!(rig.deletes(), 1, "the best-effort delete was tried");
    rig.lists(vec![page_with(owner_labels()), empty_page()]);

    let response = rig.cleanup().await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.deletes(), 2);
    assert_eq!(rig.lists_made(), 2, "the deletion is confirmed by a second list");
    Ok(())
}

#[tokio::test]
async fn a_dispatch_refused_before_any_create_is_cleaned_once_the_list_is_empty() -> TestResult {
    let rig = Rig::failing_prepare().await?;
    let mut payload = targeted_dispatch(LEASE, WORKER, ATTEMPT)?;
    payload.request = request_with(|wire| wire["spec"]["vcpu_millis"] = json!(2000))?;
    let dispatched = within(rig.provider.lease_dispatch(&payload)).await?;
    assert!(dispatched.is_err(), "{dispatched:?}");
    rig.lists(vec![empty_page()]);

    let response = rig.cleanup().await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.fake.count("POST", "/sandbox"), 0);
    assert_eq!(rig.deletes(), 0);
    assert_eq!(rig.lists_made(), 1);
    Ok(())
}

/// The broker retries a failed cleanup, so a sandbox whose delete keeps failing keeps the cleanup failing.
#[tokio::test]
async fn a_cleanup_fails_while_a_labelled_sandbox_cannot_be_deleted() -> TestResult {
    let rig = Rig::failing_prepare().await?;
    rig.fake
        .json("DELETE", &sandbox_route(), 500, json!({"message": "boom"}));
    rig.dispatch_fails().await?;
    rig.lists(vec![page_with(owner_labels())]);

    let first = rig.cleanup().await?;
    let retried = rig.cleanup().await?;

    assert!(matches!(first, ProviderCleanupResponse::Failed { .. }), "{first:?}");
    assert!(matches!(retried, ProviderCleanupResponse::Failed { .. }), "{retried:?}");
    assert_eq!(rig.deletes(), 3, "the best-effort delete and one per cleanup");
    Ok(())
}

#[tokio::test]
async fn a_cleanup_fails_while_the_list_still_shows_the_sandbox_after_its_delete() -> TestResult {
    let rig = Rig::failing_prepare().await?;
    rig.fake
        .json("DELETE", &sandbox_route(), 500, json!({"message": "boom"}));
    rig.dispatch_fails().await?;
    rig.fake.json("DELETE", &sandbox_route(), 200, json!({}));
    rig.lists(vec![page_with(owner_labels())]);

    let response = rig.cleanup().await?;

    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    assert_eq!(rig.lists_made(), 2);
    Ok(())
}

#[tokio::test]
async fn a_sandbox_whose_deletion_daytona_accepted_counts_as_gone() -> TestResult {
    let rig = Rig::failing_prepare().await?;
    rig.dispatch_fails().await?;
    rig.lists(vec![json!({
        "items": [{"id": SANDBOX, "state": "destroying", "desiredState": "destroyed", "labels": owner_labels()}],
        "nextCursor": null,
    })]);

    let response = rig.cleanup().await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.deletes(), 1, "only the best-effort delete");
    Ok(())
}

/// Should Daytona ever ignore the label filter, the worker still deletes only its own attempt's sandbox.
#[tokio::test]
async fn a_listed_sandbox_without_the_attempt_label_is_left_alone() -> TestResult {
    let rig = Rig::failing_prepare().await?;
    rig.dispatch_fails().await?;
    rig.lists(vec![page_with(
        json!({"trogon.lease_id": LEASE, "trogon.attempt_id": "attempt-b"}),
    )]);

    let response = rig.cleanup().await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.deletes(), 1, "only the best-effort delete");
    Ok(())
}

#[tokio::test]
async fn the_sandbox_carries_and_the_list_filters_by_the_lease_and_attempt_labels() -> TestResult {
    let rig = Rig::failing_prepare().await?;
    rig.dispatch_fails().await?;
    rig.lists(vec![empty_page()]);

    rig.cleanup().await?;

    let created = rig.fake.calls("POST", "/sandbox");
    let labels = &created.first().ok_or("no create")?.json()["labels"];
    assert_eq!(labels["trogon.lease_id"], LEASE);
    assert_eq!(labels["trogon.attempt_id"], ATTEMPT);
    let listed = rig.fake.calls("GET", "/sandbox");
    let query: BTreeMap<String, String> =
        url::form_urlencoded::parse(listed.first().ok_or("no list")?.query.as_bytes())
            .into_owned()
            .collect();
    let filter: Value = serde_json::from_str(query.get("labels").ok_or("no labels filter")?)?;
    assert_eq!(filter, owner_labels());
    assert_eq!(query.get("includeErroredDeleted").map(String::as_str), Some("true"));
    Ok(())
}

#[tokio::test]
async fn the_list_follows_every_page() -> TestResult {
    let rig = Rig::failing_prepare().await?;
    rig.dispatch_fails().await?;
    rig.lists(vec![json!({"items": [], "nextCursor": "page-2"}), empty_page()]);

    let response = rig.cleanup().await?;

    assert!(cleaned(&response), "{response:?}");
    let listed = rig.fake.calls("GET", "/sandbox");
    assert_eq!(listed.len(), 2);
    assert!(listed[1].query.contains("cursor=page-2"), "{}", listed[1].query);
    Ok(())
}

/// The attempt's labels name its sandbox, so a leftover goes even while the lease holds another sandbox, which stays
/// held.
#[tokio::test]
async fn a_labelled_leftover_goes_while_the_lease_holds_another_sandbox() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let directory = tempfile::tempdir()?;
    let provider = fake.provider()?;
    let ledger = open_ledger(&directory.path().join("ledger.sqlite3"), WORKER)?;
    provider.configure_dispatch_ledger(ledger.clone())?;
    within(provider.lease(&request()?, &lease_id(LEASE))).await??;
    let identity = targeted_cleanup(LEASE, WORKER, ATTEMPT)?.identity;
    let failed = ledger
        .dispatch(&identity, &TenantId::new("t")?, || async {
            Err::<trogon_sandbox_contract::ProviderLease, _>(trogon_sandbox_protocol::AttemptLedgerError::Locked)
        })
        .await;
    assert!(failed.is_err(), "{failed:?}");
    let leftover = json!({
        "items": [{"id": "sbx-old", "state": "error", "desiredState": "started", "labels": owner_labels()}],
        "nextCursor": null,
    });
    fake.script(
        "GET",
        "/sandbox",
        vec![Reply::json(200, leftover), Reply::json(200, empty_page())],
    );
    fake.json("DELETE", "/sandbox/sbx-old", 200, json!({}));

    let retired = Arc::new(AtomicUsize::new(0));
    let counted = retired.clone();
    let response =
        within(
            provider.cleanup_dispatch_retiring(&targeted_cleanup(LEASE, WORKER, ATTEMPT)?, None, |_| async move {
                counted.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(fake.count("DELETE", "/sandbox/sbx-old"), 1);
    assert_eq!(fake.count("DELETE", &sandbox_route()), 0, "the held sandbox stays");
    assert_eq!(provider.active_lease_count().await, 1);
    assert_eq!(
        retired.load(Ordering::SeqCst),
        0,
        "the held sandbox's terminals stay open"
    );
    Ok(())
}

/// A lease that holds no sandbox has its terminals retired once, before its labelled leftovers are deleted.
#[tokio::test]
async fn a_labelled_cleanup_of_a_lease_holding_nothing_retires_it_once() -> TestResult {
    let rig = Rig::failing_prepare().await?;
    rig.fake.json("DELETE", &sandbox_route(), 200, json!({}));
    rig.dispatch_fails().await?;
    let deletes_before = rig.deletes();
    let twice = json!({
        "items": [
            {"id": SANDBOX, "state": "error", "desiredState": "started", "labels": owner_labels()},
            {"id": "sbx-second", "state": "error", "desiredState": "started", "labels": owner_labels()},
        ],
        "nextCursor": null,
    });
    rig.fake.json("DELETE", "/sandbox/sbx-second", 200, json!({}));
    rig.lists(vec![twice, empty_page()]);
    let retired = Arc::new(AtomicUsize::new(0));
    let counted = retired.clone();
    let fake = &rig.fake;
    let response = within(rig.provider.cleanup_dispatch_retiring(
        &targeted_cleanup(LEASE, WORKER, ATTEMPT)?,
        None,
        |_| async move {
            let deleted = fake.count("DELETE", &sandbox_route()) + fake.count("DELETE", "/sandbox/sbx-second");
            assert_eq!(deleted, deletes_before, "retired before any delete");
            counted.fetch_add(1, Ordering::SeqCst);
        },
    ))
    .await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.deletes(), deletes_before + 1);
    assert_eq!(rig.fake.count("DELETE", "/sandbox/sbx-second"), 1);
    assert_eq!(retired.load(Ordering::SeqCst), 1);
    Ok(())
}
