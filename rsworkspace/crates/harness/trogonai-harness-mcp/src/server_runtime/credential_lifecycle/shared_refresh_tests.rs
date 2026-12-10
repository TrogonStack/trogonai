use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{HttpTransport, Timer};

use super::tests::{authorizer, credentials, refusing, server, store, stored_access_token};
use super::*;
use crate::server_runtime::server::NoLegacyUrlWaiters;
use std::future::Future;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};

const ENDPOINT: &str = "https://mcp.example.com/mcp";

struct HeldIssuer {
    http: ScriptedTransport,
    released: AtomicBool,
}

#[async_trait::async_trait]
impl HttpTransport for HeldIssuer {
    async fn send(
        &self,
        request: trogonai_harness_host::HttpRequest,
    ) -> Result<trogonai_harness_host::HttpResponse, trogonai_harness_host::HttpError> {
        let response = self.http.send(request).await?;
        futures_util::future::poll_fn(|_| {
            if self.released.load(std::sync::atomic::Ordering::Acquire) {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await;
        Ok(response)
    }
}

struct HeldTimer;

#[async_trait::async_trait]
impl Timer for HeldTimer {
    async fn sleep(&self, _: Duration) {
        std::future::pending::<()>().await;
    }
}

#[test]
fn independent_stores_exchange_a_rotating_refresh_token_only_once() {
    let home = Arc::new(MemoryPrivateDir::new());
    let first_store = store(&home);
    let second_store = store(&home);
    let cancel = CancelToken::new();
    let mut original = credentials("access-0");
    original.refresh_token = Some(Credential::new("R0").unwrap());
    block_on(first_store.save("docs", &original, &cancel)).unwrap();
    let issuer = Arc::new(HeldIssuer {
        http: ScriptedTransport::new()
            .answering(ScriptedReply::json(
                r#"{"access_token":"access-1","refresh_token":"R1","token_type":"Bearer","expires_in":10000}"#,
            ))
            .answering(refusing(400, r#"{"error":"invalid_grant"}"#)),
        released: AtomicBool::new(false),
    });
    let authorizer = Authorizer::new(
        issuer.clone(),
        Arc::new(FixedClock::new()),
        Arc::new(HeldTimer),
        Arc::new(FixedEntropy::repeating([7])),
    );
    let waiters = NoLegacyUrlWaiters;
    let first = CredentialLifecycle {
        authorizer: &authorizer,
        store: &first_store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let second = CredentialLifecycle {
        store: &second_store,
        ..first
    };
    let mut a = server();
    a.auth_credentials = Some(original.clone());
    a.auth_credentials_stored = true;
    let mut b = server();
    b.auth_credentials = Some(original);
    b.auth_credentials_stored = true;
    let mut a_refresh = Box::pin(refresh_shared_credentials(&mut a, &first, 3_600_000));
    let mut b_refresh = Box::pin(refresh_shared_credentials(&mut b, &second, 3_600_000));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(matches!(a_refresh.as_mut().poll(&mut context), Poll::Pending));
    assert_eq!(issuer.http.sent().len(), 1, "first issuer response is held");
    assert!(matches!(b_refresh.as_mut().poll(&mut context), Poll::Pending));
    assert_eq!(
        issuer.http.sent().len(),
        1,
        "the contender must wait before exchanging R0"
    );
    issuer.released.store(true, Ordering::Release);
    assert!(block_on(a_refresh).unwrap());
    assert!(block_on(b_refresh).unwrap());
    assert_eq!(issuer.http.sent().len(), 1);
    let sent = issuer.http.sent();
    assert!(String::from_utf8_lossy(sent[0].body.as_ref().unwrap()).contains("refresh_token=R0"));
    assert_eq!(a.auth_credentials, b.auth_credentials);
    let durable = block_on(second_store.load(stored_query("docs", a.auth_credentials.as_ref().unwrap()), &cancel))
        .unwrap()
        .unwrap();
    assert_eq!(durable.refresh_token.as_ref().map(Credential::expose), Some("R1"));
    assert_eq!(durable.access_token.expose(), "access-1");
}

fn held_issuer(reply: ScriptedReply) -> (Arc<HeldIssuer>, Authorizer) {
    let issuer = Arc::new(HeldIssuer {
        http: ScriptedTransport::new().answering(reply),
        released: AtomicBool::new(false),
    });
    let authorizer = Authorizer::new(
        issuer.clone(),
        Arc::new(FixedClock::new()),
        Arc::new(HeldTimer),
        Arc::new(FixedEntropy::repeating([7])),
    );
    (issuer, authorizer)
}

fn assert_pending(future: std::pin::Pin<&mut impl std::future::Future>) {
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(matches!(future.poll(&mut context), Poll::Pending));
}

fn concurrent_change_while_issuer_is_held(new_login: bool, refused: bool) {
    let home = Arc::new(MemoryPrivateDir::new());
    let store = store(&home);
    let other = self::store(&home);
    let cancel = CancelToken::new();
    let original = credentials("access-0");
    block_on(store.save("docs", &original, &cancel)).unwrap();
    let reply = if refused {
        refusing(400, r#"{"error":"invalid_grant"}"#)
    } else {
        ScriptedReply::json(
            r#"{"access_token":"obsolete","refresh_token":"R1","token_type":"Bearer","expires_in":10000}"#,
        )
    };
    let (issuer, authorizer) = held_issuer(reply);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(original.clone());
    server.auth_credentials_stored = true;
    let mut renewal = Box::pin(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000));
    assert_pending(renewal.as_mut());
    assert_eq!(issuer.http.sent().len(), 1);
    let mut newer = credentials("new-login");
    newer.client_id = Some("new-client".to_owned());
    newer.refresh_token = Some(Credential::new("new-grant").unwrap());
    newer.expires_at_ms = 10_000_000;
    if new_login {
        block_on(other.save("docs", &newer, &cancel)).unwrap();
    } else {
        block_on(other.delete("docs", ENDPOINT, &cancel)).unwrap();
    }
    issuer.released.store(true, std::sync::atomic::Ordering::Release);
    let result = block_on(renewal);
    let durable = block_on(other.load(stored_query("docs", &original), &cancel)).unwrap();
    if new_login {
        assert!(result.unwrap());
        assert_eq!(durable, Some(newer.clone()));
        assert_eq!(server.auth_credentials, Some(newer));
        assert_eq!(server.credential_standing, CredentialStanding::Usable);
    } else {
        assert!(matches!(result, Err(CredentialError::AuthenticationRequired)));
        assert!(durable.is_none());
        assert!(server.auth_credentials.is_none());
    }
}

#[test]
fn logout_during_held_refresh_is_not_undone_by_publication() {
    concurrent_change_while_issuer_is_held(false, false);
}

#[test]
fn newer_login_during_held_refresh_wins_over_publication() {
    concurrent_change_while_issuer_is_held(true, false);
}

#[test]
fn refusal_of_old_refresh_adopts_a_newer_usable_login() {
    concurrent_change_while_issuer_is_held(true, true);
}

#[test]
fn refusal_of_old_refresh_preserves_concurrent_logout() {
    concurrent_change_while_issuer_is_held(false, true);
}

#[test]
fn another_login_progresses_while_a_refresh_issuer_is_held() {
    let home = Arc::new(MemoryPrivateDir::new());
    let store = store(&home);
    let other = self::store(&home);
    let cancel = CancelToken::new();
    let original = credentials("access-0");
    block_on(store.save("docs", &original, &cancel)).unwrap();
    block_on(other.save("other", &original, &cancel)).unwrap();
    let (issuer, authorizer) = held_issuer(ScriptedReply::json(
        r#"{"access_token":"first-new","token_type":"Bearer","expires_in":10000}"#,
    ));
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"access_token":"other-new","token_type":"Bearer","expires_in":10000}"#,
    )));
    let other_authorizer = self::authorizer(&http);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let other_lifecycle = CredentialLifecycle {
        authorizer: &other_authorizer,
        store: &other,
        ..lifecycle
    };
    let mut a = server();
    a.auth_credentials = Some(original.clone());
    a.auth_credentials_stored = true;
    let mut b = server();
    b.config.name = "other".to_owned();
    b.auth_credentials = Some(original);
    b.auth_credentials_stored = true;
    let mut renewal = Box::pin(refresh_shared_credentials(&mut a, &lifecycle, 3_600_000));
    assert_pending(renewal.as_mut());
    assert!(block_on(refresh_shared_credentials(&mut b, &other_lifecycle, 3_600_000)).unwrap());
    assert_eq!(http.sent().len(), 1);
    assert!(!issuer.released.load(std::sync::atomic::Ordering::Acquire));
    issuer.released.store(true, std::sync::atomic::Ordering::Release);
    assert!(block_on(renewal).unwrap());
}

fn contender_can_stop_waiting(cancel_wait: bool) {
    let home = Arc::new(MemoryPrivateDir::new());
    let store = store(&home);
    let other = self::store(&home);
    let cancel = CancelToken::new();
    let contender_cancel = CancelToken::new();
    let original = credentials("access-0");
    block_on(store.save("docs", &original, &cancel)).unwrap();
    let (issuer, authorizer) = held_issuer(ScriptedReply::json(
        r#"{"access_token":"first-new","token_type":"Bearer","expires_in":10000}"#,
    ));
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let contender = CredentialLifecycle {
        store: &other,
        cancel: &contender_cancel,
        budget: Duration::from_millis(30),
        ..lifecycle
    };
    let mut a = server();
    a.auth_credentials = Some(original.clone());
    a.auth_credentials_stored = true;
    let mut b = server();
    b.auth_credentials = Some(original);
    b.auth_credentials_stored = true;
    let mut renewal = Box::pin(refresh_shared_credentials(&mut a, &lifecycle, 3_600_000));
    assert_pending(renewal.as_mut());
    let mut waiting = Box::pin(refresh_shared_credentials(&mut b, &contender, 3_600_000));
    assert_pending(waiting.as_mut());
    if cancel_wait {
        contender_cancel.cancel();
    }
    let error = block_on(waiting).unwrap_err();
    if cancel_wait {
        assert!(matches!(
            error,
            CredentialError::Authorization(AuthorizationError::Cancelled)
        ));
    } else {
        assert!(matches!(
            error,
            CredentialError::Authorization(AuthorizationError::TimedOut)
        ));
    }
    assert_eq!(issuer.http.sent().len(), 1);
    issuer.released.store(true, std::sync::atomic::Ordering::Release);
    assert!(block_on(renewal).unwrap());
    assert_eq!(stored_access_token(&store).as_deref(), Some("first-new"));
}

#[test]
fn a_contender_can_cancel_while_waiting_for_refresh_ownership() {
    contender_can_stop_waiting(true);
}

#[test]
fn a_contender_can_time_out_while_waiting_for_refresh_ownership() {
    contender_can_stop_waiting(false);
}

#[test]
fn retirement_does_not_wait_on_held_refresh_or_allow_its_publication() {
    let home = Arc::new(MemoryPrivateDir::new());
    let publication = crate::credential_store::CredentialPublication::default();
    let store = store(&home).with_publication(publication.clone());
    let cancel = CancelToken::new();
    let original = credentials("access-0");
    block_on(store.save("docs", &original, &cancel)).unwrap();
    let (issuer, authorizer) = held_issuer(ScriptedReply::json(
        r#"{"access_token":"obsolete","token_type":"Bearer","expires_in":10000}"#,
    ));
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(original.clone());
    server.auth_credentials_stored = true;
    let mut renewal = Box::pin(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000));
    assert_pending(renewal.as_mut());
    publication.retire();
    assert!(!issuer.released.load(std::sync::atomic::Ordering::Acquire));
    issuer.released.store(true, std::sync::atomic::Ordering::Release);
    assert!(matches!(
        block_on(renewal),
        Err(CredentialError::Stored(StoreError::Cancelled))
    ));
    assert_eq!(stored_access_token(&store).as_deref(), Some("access-0"));
    assert_eq!(server.auth_credentials, Some(original));
}

#[test]
fn refused_refresh_publication_reports_failure_without_rejecting_the_login() {
    let home = Arc::new(MemoryPrivateDir::new());
    let store = store(&home);
    let cancel = CancelToken::new();
    let original = credentials("access-0");
    block_on(store.save("docs", &original, &cancel)).unwrap();
    let (issuer, authorizer) = held_issuer(ScriptedReply::json(
        r#"{"access_token":"rotated-but-not-saved","refresh_token":"R1","token_type":"Bearer","expires_in":10000}"#,
    ));
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(original.clone());
    server.auth_credentials_stored = true;
    let mut renewal = Box::pin(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000));
    assert_pending(renewal.as_mut());
    home.faults().fail_rename();
    issuer.released.store(true, std::sync::atomic::Ordering::Release);
    assert!(matches!(block_on(renewal), Err(CredentialError::Stored(_))));
    assert_eq!(server.auth_credentials, Some(original));
    assert_eq!(server.credential_standing, CredentialStanding::Usable);
}

#[test]
fn a_never_stored_refresh_cannot_undo_a_login_followed_by_logout() {
    let home = Arc::new(MemoryPrivateDir::new());
    let store = store(&home);
    let other = self::store(&home);
    let cancel = CancelToken::new();
    let original = credentials("never-stored");
    let (issuer, authorizer) = held_issuer(ScriptedReply::json(
        r#"{"access_token":"obsolete","token_type":"Bearer","expires_in":10000}"#,
    ));
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(original.clone());
    let mut renewal = Box::pin(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000));
    assert_pending(renewal.as_mut());
    block_on(other.save("docs", &credentials("new-login"), &cancel)).unwrap();
    block_on(other.delete("docs", ENDPOINT, &cancel)).unwrap();
    issuer.released.store(true, std::sync::atomic::Ordering::Release);
    assert!(matches!(
        block_on(renewal),
        Err(CredentialError::AuthenticationRequired)
    ));
    assert!(
        block_on(other.load(stored_query("docs", &original), &cancel))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_concurrent_replacement_that_is_due_is_renewed_before_success() {
    let home = Arc::new(MemoryPrivateDir::new());
    let store = store(&home);
    let other = self::store(&home);
    let cancel = CancelToken::new();
    let original = credentials("original");
    block_on(store.save("docs", &original, &cancel)).unwrap();
    let issuer = Arc::new(HeldIssuer {
        http: ScriptedTransport::new()
            .answering(refusing(400, r#"{"error":"invalid_grant"}"#))
            .answering(ScriptedReply::json(
                r#"{"access_token":"latest","refresh_token":"latest-grant","token_type":"Bearer","expires_in":10000}"#,
            )),
        released: AtomicBool::new(false),
    });
    let authorizer = Authorizer::new(
        issuer.clone(),
        Arc::new(FixedClock::new()),
        Arc::new(HeldTimer),
        Arc::new(FixedEntropy::repeating([7])),
    );
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(original);
    server.auth_credentials_stored = true;
    let mut renewal = Box::pin(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000));
    assert_pending(renewal.as_mut());
    let mut newer = credentials("new-but-due");
    newer.refresh_token = Some(Credential::new("new-grant").unwrap());
    block_on(other.save("docs", &newer, &cancel)).unwrap();
    issuer.released.store(true, std::sync::atomic::Ordering::Release);
    assert!(block_on(renewal).unwrap());
    assert!(!server.auth_credentials.as_ref().unwrap().needs_refresh(3_600_000));
    assert_eq!(issuer.http.sent().len(), 2);
    let sent = issuer.http.sent();
    assert!(String::from_utf8_lossy(sent[1].body.as_ref().unwrap()).contains("refresh_token=new-grant"));
    assert_eq!(stored_access_token(&store).as_deref(), Some("latest"));
}

#[test]
fn retirement_does_not_wait_for_refresh_publication_contending_on_the_store() {
    let home = Arc::new(MemoryPrivateDir::new());
    let publication = crate::credential_store::CredentialPublication::default();
    let store = store(&home).with_publication(publication.clone());
    let cancel = CancelToken::new();
    let original = credentials("access-0");
    block_on(store.save("docs", &original, &cancel)).unwrap();
    let directory = home
        .dir(trogonai_harness_types::Profile::DIR_NAME)
        .unwrap()
        .dir(trogonai_harness_types::Profile::MCP_CREDENTIALS_DIR)
        .unwrap();
    let (issuer, authorizer) = held_issuer(ScriptedReply::json(
        r#"{"access_token":"obsolete","token_type":"Bearer","expires_in":10000}"#,
    ));
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(original);
    server.auth_credentials_stored = true;
    let mut renewal = Box::pin(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000));
    assert_pending(renewal.as_mut());
    directory.hold_lock("credentials.lock");
    issuer.released.store(true, std::sync::atomic::Ordering::Release);
    assert_pending(renewal.as_mut());
    publication.retire();
    directory.release_lock("credentials.lock");
    assert!(matches!(
        block_on(renewal),
        Err(CredentialError::Stored(StoreError::Cancelled))
    ));
    assert_eq!(stored_access_token(&store).as_deref(), Some("access-0"));
}

#[test]
fn dropping_a_refresh_waiting_for_its_issuer_releases_login_ownership() {
    let home = Arc::new(MemoryPrivateDir::new());
    let store = store(&home);
    let cancel = CancelToken::new();
    let original = credentials("access-0");
    block_on(store.save("docs", &original, &cancel)).unwrap();
    let (_issuer, authorizer) = held_issuer(ScriptedReply::json(r#"{"access_token":"discarded"}"#));
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut a = server();
    a.auth_credentials = Some(original.clone());
    a.auth_credentials_stored = true;
    let mut renewal = Box::pin(refresh_shared_credentials(&mut a, &lifecycle, 3_600_000));
    assert_pending(renewal.as_mut());
    drop(renewal);
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"access_token":"next-owner","token_type":"Bearer","expires_in":10000}"#,
    )));
    let authorizer = self::authorizer(&http);
    let other = self::store(&home);
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &other,
        ..lifecycle
    };
    let mut b = server();
    b.auth_credentials = Some(original);
    b.auth_credentials_stored = true;
    assert!(block_on(refresh_shared_credentials(&mut b, &lifecycle, 3_600_000)).unwrap());
    assert_eq!(http.sent().len(), 1);
}

#[test]
fn a_never_stored_contender_cannot_undo_logout_while_waiting_for_ownership() {
    let home = Arc::new(MemoryPrivateDir::new());
    let store = store(&home);
    let other = self::store(&home);
    let cancel = CancelToken::new();
    let original = credentials("never-stored");
    let issuer = Arc::new(HeldIssuer {
        http: ScriptedTransport::new()
            .answering(ScriptedReply::json(
                r#"{"access_token":"obsolete-first","token_type":"Bearer","expires_in":10000}"#,
            ))
            .answering(ScriptedReply::json(
                r#"{"access_token":"obsolete-second","token_type":"Bearer","expires_in":10000}"#,
            )),
        released: AtomicBool::new(false),
    });
    let authorizer = Authorizer::new(
        issuer.clone(),
        Arc::new(FixedClock::new()),
        Arc::new(HeldTimer),
        Arc::new(FixedEntropy::repeating([7])),
    );
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let contender = CredentialLifecycle {
        store: &other,
        ..lifecycle
    };
    let mut a = server();
    a.auth_credentials = Some(original.clone());
    let mut b = server();
    b.auth_credentials = Some(original.clone());
    let mut first = Box::pin(refresh_shared_credentials(&mut a, &lifecycle, 3_600_000));
    assert_pending(first.as_mut());
    let mut second = Box::pin(refresh_shared_credentials(&mut b, &contender, 3_600_000));
    assert_pending(second.as_mut());
    assert_eq!(issuer.http.sent().len(), 1);
    block_on(other.save("docs", &credentials("new-login"), &cancel)).unwrap();
    block_on(other.delete("docs", ENDPOINT, &cancel)).unwrap();
    issuer.released.store(true, std::sync::atomic::Ordering::Release);
    assert!(matches!(block_on(first), Err(CredentialError::AuthenticationRequired)));
    assert!(matches!(block_on(second), Err(CredentialError::AuthenticationRequired)));
    assert_eq!(issuer.http.sent().len(), 1);
    assert!(
        block_on(other.load(stored_query("docs", &original), &cancel))
            .unwrap()
            .is_none()
    );
}
