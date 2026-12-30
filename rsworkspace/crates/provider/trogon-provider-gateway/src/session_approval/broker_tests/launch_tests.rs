//! Independent launch-role publication through the authenticated broker path.

use trogon_model_access::provider_connection::validation::session::ReadyLaunch;

use super::super::pins::Decision;
use super::constants::FAR_FUTURE_MS;
use super::fixture::Fixture;
use super::fixture::approve;
use super::fixture::approve_err;
use super::fixture::assert_closed;
use super::fixture::assert_refused;
use super::fixture::assert_watch_closed;
use super::fixture::assert_watch_denied;
use super::fixture::revoke;
use super::fixture::revoke_err;
use super::fixture::wait_withdrawn;

fn launch_pins(decision: &Decision) -> ReadyLaunch {
    let Decision::Launch(pins) = decision else {
        panic!("expected launch decision");
    };
    (**pins).clone()
}

#[tokio::test]
async fn launch_publishes_exact_retry_and_reader_watch() {
    let fixture = Fixture::start().await;
    let issuer = fixture.launch_approvals().await;
    let reader = fixture.reader_approvals().await;
    let decision = fixture.parse_launch();
    let pins = launch_pins(&decision);

    assert_watch_denied(reader.watch_launch(pins.clone()).await);

    let revision = approve(&issuer, &decision, FAR_FUTURE_MS).await;
    assert!(revision > 0);
    assert_eq!(approve(&issuer, &decision, FAR_FUTURE_MS).await, revision);
    assert_refused(approve_err(&issuer, &decision, FAR_FUTURE_MS + 1).await);

    let mut wrong_attempt = pins.clone();
    wrong_attempt.attempt = "other-attempt".into();
    assert_watch_denied(reader.watch_launch(wrong_attempt).await);

    let mut wrong_digest = pins.clone();
    wrong_digest.start_digest[0] ^= 1;
    assert_watch_denied(reader.watch_launch(wrong_digest).await);

    let watched = reader.watch_launch(pins).await.unwrap();
    assert!(*watched.live.borrow());
}

#[tokio::test]
async fn launch_stale_revision_is_refused_without_withdrawing_live() {
    let fixture = Fixture::start().await;
    let issuer = fixture.launch_approvals().await;
    let reader = fixture.reader_approvals().await;
    let decision = fixture.parse_launch();
    let pins = launch_pins(&decision);
    let revision = approve(&issuer, &decision, FAR_FUTURE_MS).await;
    let watched = reader.watch_launch(pins.clone()).await.unwrap();
    assert!(*watched.live.borrow());

    assert_refused(revoke_err(&issuer, &decision, 0).await);
    assert_refused(revoke_err(&issuer, &decision, revision + 1).await);
    reader.watch_launch(pins.clone()).await.unwrap();
    assert!(*watched.live.borrow());
    assert!(!watched.live.has_changed().unwrap_or(true));

    assert_eq!(revoke(&issuer, &decision, revision).await, revision);
    wait_withdrawn(watched.live.clone()).await;
    assert_watch_closed(reader.watch_launch(pins).await);
}

#[tokio::test]
async fn launch_exact_revoke_withdraws_watch_and_blocks_regrant() {
    let fixture = Fixture::start().await;
    let issuer = fixture.launch_approvals().await;
    let reader = fixture.reader_approvals().await;
    let decision = fixture.parse_launch();
    let pins = launch_pins(&decision);
    let revision = approve(&issuer, &decision, FAR_FUTURE_MS).await;
    let watched = reader.watch_launch(pins.clone()).await.unwrap();
    assert!(*watched.live.borrow());

    assert_eq!(revoke(&issuer, &decision, revision).await, revision);
    wait_withdrawn(watched.live.clone()).await;
    assert!(!*watched.live.borrow());
    assert_watch_closed(reader.watch_launch(pins).await);
    assert_closed(approve_err(&issuer, &decision, FAR_FUTURE_MS).await);
    assert_closed(revoke_err(&issuer, &decision, revision).await);
}
