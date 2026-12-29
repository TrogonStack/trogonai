//! Independent primary-role publication through the authenticated broker path.

use trogon_model_access::provider_connection::validation::session::PrimaryAccessPins;
use trogon_model_access::provider_connection::validation::session::ReadyLaunch;
use trogon_session_store::SessionKey;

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

fn primary_pins(decision: &Decision) -> PrimaryAccessPins {
    let Decision::Primary(pins) = decision else {
        panic!("expected primary decision");
    };
    (**pins).clone()
}

fn launch_pins(decision: &Decision) -> ReadyLaunch {
    let Decision::Launch(pins) = decision else {
        panic!("expected launch decision");
    };
    (**pins).clone()
}

#[tokio::test]
async fn primary_publishes_exact_retry_and_reader_watch() {
    let fixture = Fixture::start().await;
    let issuer = fixture.primary_approvals().await;
    let reader = fixture.reader_approvals().await;
    let decision = fixture.parse_primary();
    let pins = primary_pins(&decision);

    assert_watch_denied(reader.watch_primary(pins.clone()).await);

    let revision = approve(&issuer, &decision, FAR_FUTURE_MS).await;
    assert!(revision > 0);
    assert_eq!(approve(&issuer, &decision, FAR_FUTURE_MS).await, revision);
    assert_refused(approve_err(&issuer, &decision, FAR_FUTURE_MS + 1).await);

    let mut wrong_plan = pins.clone();
    wrong_plan.plan_digest[0] ^= 1;
    assert_watch_denied(reader.watch_primary(wrong_plan).await);

    let mut wrong_model = pins.clone();
    wrong_model.model = "other-model".into();
    assert_watch_denied(reader.watch_primary(wrong_model).await);

    let watched = reader.watch_primary(pins).await.unwrap();
    assert!(*watched.live.borrow());
}

#[tokio::test]
async fn primary_stale_revision_is_refused_without_withdrawing_live() {
    let fixture = Fixture::start().await;
    let issuer = fixture.primary_approvals().await;
    let reader = fixture.reader_approvals().await;
    let decision = fixture.parse_primary();
    let pins = primary_pins(&decision);
    let revision = approve(&issuer, &decision, FAR_FUTURE_MS).await;
    let watched = reader.watch_primary(pins.clone()).await.unwrap();
    assert!(*watched.live.borrow());

    assert_refused(revoke_err(&issuer, &decision, 0).await);
    assert_refused(revoke_err(&issuer, &decision, revision + 1).await);
    reader.watch_primary(pins.clone()).await.unwrap();
    assert!(*watched.live.borrow());
    assert!(!watched.live.has_changed().unwrap_or(true));

    assert_eq!(revoke(&issuer, &decision, revision).await, revision);
    wait_withdrawn(watched.live.clone()).await;
    assert_watch_closed(reader.watch_primary(pins).await);
}

#[tokio::test]
async fn primary_exact_revoke_withdraws_watch_and_blocks_regrant() {
    let fixture = Fixture::start().await;
    let issuer = fixture.primary_approvals().await;
    let reader = fixture.reader_approvals().await;
    let decision = fixture.parse_primary();
    let pins = primary_pins(&decision);
    let revision = approve(&issuer, &decision, FAR_FUTURE_MS).await;
    let watched = reader.watch_primary(pins.clone()).await.unwrap();
    assert!(*watched.live.borrow());

    assert_eq!(revoke(&issuer, &decision, revision).await, revision);
    wait_withdrawn(watched.live.clone()).await;
    assert!(!*watched.live.borrow());
    assert_watch_closed(reader.watch_primary(pins).await);
    assert_closed(approve_err(&issuer, &decision, FAR_FUTURE_MS).await);
    assert_closed(revoke_err(&issuer, &decision, revision).await);
}

#[tokio::test]
async fn launch_and_primary_keep_separate_live_signals() {
    let fixture = Fixture::start().await;
    let launch_issuer = fixture.launch_approvals().await;
    let primary_issuer = fixture.primary_approvals().await;
    let reader = fixture.reader_approvals().await;
    let launch = fixture.parse_launch();
    let primary = fixture.parse_primary();
    let launch_pins = launch_pins(&launch);
    let primary_pins = primary_pins(&primary);

    let launch_revision = approve(&launch_issuer, &launch, FAR_FUTURE_MS).await;
    let primary_revision = approve(&primary_issuer, &primary, FAR_FUTURE_MS).await;
    let watched_launch = reader.watch_launch(launch_pins).await.unwrap();
    let watched_primary = reader.watch_primary(primary_pins).await.unwrap();
    assert!(!watched_launch.live.same_channel(&watched_primary.live));
    assert!(*watched_launch.live.borrow());
    assert!(*watched_primary.live.borrow());

    assert_eq!(revoke(&launch_issuer, &launch, launch_revision).await, launch_revision);
    wait_withdrawn(watched_launch.live.clone()).await;
    assert!(*watched_primary.live.borrow());
    assert!(!watched_primary.live.has_changed().unwrap_or(true));

    assert_eq!(
        revoke(&primary_issuer, &primary, primary_revision).await,
        primary_revision
    );
    wait_withdrawn(watched_primary.live.clone()).await;
}

#[tokio::test]
async fn watch_worker_requires_both_grants_and_rejects_live_pin_splices() {
    let fixture = Fixture::start().await;
    let launch_issuer = fixture.launch_approvals().await;
    let primary_issuer = fixture.primary_approvals().await;
    let reader = fixture.reader_approvals().await;
    let launch_decision = fixture.parse_launch();
    let primary_decision = fixture.parse_primary();
    let launch = launch_pins(&launch_decision);
    let primary = primary_pins(&primary_decision);

    assert_watch_denied(reader.watch_worker(launch.clone(), primary.clone()).await);

    approve(&launch_issuer, &launch_decision, FAR_FUTURE_MS).await;
    assert_watch_denied(reader.watch_worker(launch.clone(), primary.clone()).await);

    approve(&primary_issuer, &primary_decision, FAR_FUTURE_MS).await;
    let (paired_launch, paired_primary) = reader.watch_worker(launch.clone(), primary.clone()).await.unwrap();
    assert!(!paired_launch.live.same_channel(&paired_primary.live));
    assert!(*paired_launch.live.borrow());
    assert!(*paired_primary.live.borrow());

    let mut other_launch = launch.clone();
    other_launch.attempt = "attempt-2".into();
    let mut other_primary = primary.clone();
    other_primary.attempt = "attempt-2".into();
    launch_issuer
        .approve_launch(&other_launch, FAR_FUTURE_MS)
        .await
        .unwrap();
    primary_issuer
        .approve_primary(&other_primary, FAR_FUTURE_MS)
        .await
        .unwrap();
    let (live_other_launch, live_other_primary) = reader
        .watch_worker(other_launch.clone(), other_primary.clone())
        .await
        .unwrap();
    assert!(*live_other_launch.live.borrow());
    assert!(*live_other_primary.live.borrow());
    assert_watch_denied(reader.watch_worker(launch.clone(), other_primary).await);
    assert_watch_denied(reader.watch_worker(other_launch, primary.clone()).await);

    let mut session_launch = launch.clone();
    session_launch.key = SessionKey::new(session_launch.key.namespace().clone(), "other-session").unwrap();
    let mut session_primary = primary.clone();
    session_primary.key = session_launch.key.clone();
    launch_issuer
        .approve_launch(&session_launch, FAR_FUTURE_MS)
        .await
        .unwrap();
    primary_issuer
        .approve_primary(&session_primary, FAR_FUTURE_MS)
        .await
        .unwrap();
    let (live_session_launch, live_session_primary) = reader
        .watch_worker(session_launch.clone(), session_primary.clone())
        .await
        .unwrap();
    assert!(*live_session_launch.live.borrow());
    assert!(*live_session_primary.live.borrow());
    assert_watch_denied(reader.watch_worker(launch, session_primary).await);
    assert_watch_denied(reader.watch_worker(session_launch, primary).await);
}

#[tokio::test]
async fn watch_worker_withdrawal_keeps_independent_liveness_and_blocks_reopen() {
    let fixture = Fixture::start().await;
    let launch_issuer = fixture.launch_approvals().await;
    let primary_issuer = fixture.primary_approvals().await;
    let reader = fixture.reader_approvals().await;
    let launch_decision = fixture.parse_launch();
    let primary_decision = fixture.parse_primary();
    let launch = launch_pins(&launch_decision);
    let primary = primary_pins(&primary_decision);
    let launch_revision = approve(&launch_issuer, &launch_decision, FAR_FUTURE_MS).await;
    let primary_revision = approve(&primary_issuer, &primary_decision, FAR_FUTURE_MS).await;
    let (watched_launch, watched_primary) = reader.watch_worker(launch.clone(), primary.clone()).await.unwrap();
    assert!(!watched_launch.live.same_channel(&watched_primary.live));
    assert!(*watched_launch.live.borrow());
    assert!(*watched_primary.live.borrow());

    assert_eq!(
        revoke(&launch_issuer, &launch_decision, launch_revision).await,
        launch_revision
    );
    wait_withdrawn(watched_launch.live.clone()).await;
    assert!(*watched_primary.live.borrow());
    assert!(!watched_primary.live.has_changed().unwrap_or(true));
    assert_watch_closed(reader.watch_worker(launch.clone(), primary.clone()).await);

    assert_eq!(
        revoke(&primary_issuer, &primary_decision, primary_revision).await,
        primary_revision
    );
    wait_withdrawn(watched_primary.live.clone()).await;
    assert_watch_closed(reader.watch_worker(launch, primary).await);
}
