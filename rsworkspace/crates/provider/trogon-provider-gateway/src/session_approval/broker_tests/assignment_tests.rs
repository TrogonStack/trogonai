//! Real TLS coverage for the five independent assignment approvals.

use trogon_model_access::provider_connection::validation::session::AttemptApprovals;
use trogon_model_access::provider_connection::validation::session::RegistryAssignmentPins;

use super::constants::FAR_FUTURE_MS;
use super::fixture::Fixture;
use super::fixture::assert_watch_closed;
use super::fixture::assert_watch_denied;

async fn approve_assignment(
    launch_issuer: &AttemptApprovals,
    primary_issuer: &AttemptApprovals,
    source_issuer: &AttemptApprovals,
    pins: &RegistryAssignmentPins,
) -> (u64, u64, [u64; 3]) {
    let launch = launch_issuer.approve_launch(&pins.launch, FAR_FUTURE_MS).await.unwrap();
    let primary = primary_issuer
        .approve_primary(&pins.access, FAR_FUTURE_MS)
        .await
        .unwrap();
    let mut revisions = [0; 3];
    for (revision, source) in revisions.iter_mut().zip(&pins.sources) {
        *revision = source_issuer.approve_source(source, FAR_FUTURE_MS).await.unwrap();
    }
    (launch, primary, revisions)
}

#[tokio::test]
async fn handoff_checks_both_sessions_and_rejects_a_withdrawal_on_either_side() {
    let fixture = Fixture::start().await;
    let launch = fixture.launch_approvals().await;
    let primary = fixture.primary_approvals().await;
    let source = fixture.source_approvals().await;
    let reader = fixture.reader_approvals().await;
    let sender = fixture.parse_assignment_record("sender", "first");
    let recipient = fixture.parse_assignment_record("recipient", "second");

    assert_watch_denied(reader.check_handoff(sender.clone(), sender.clone()).await);
    approve_assignment(&launch, &primary, &source, &recipient.0).await;
    assert_watch_denied(reader.check_handoff(sender.clone(), recipient.clone()).await);
    let (_, _, revisions) = approve_assignment(&launch, &primary, &source, &sender.0).await;
    reader.check_handoff(sender.clone(), recipient.clone()).await.unwrap();
    let mut spliced = recipient.clone();
    spliced.0.sources[1] = sender.0.sources[1].clone();
    assert_watch_denied(reader.check_handoff(sender.clone(), spliced).await);

    source.revoke_source(&sender.0.sources[1], revisions[1]).await.unwrap();
    assert_watch_closed(reader.check_handoff(sender.clone(), recipient.clone()).await);
    assert_watch_closed(reader.check_handoff(recipient.clone(), sender).await);
    reader.check_assignment(recipient.0, &recipient.1).await.unwrap();
}

#[tokio::test]
async fn assignment_requires_five_exact_live_grants_and_denies_reader_authority() {
    let fixture = Fixture::start().await;
    let launch_issuer = fixture.launch_approvals().await;
    let primary_issuer = fixture.primary_approvals().await;
    let source_issuer = fixture.source_approvals().await;
    let reader = fixture.reader_approvals().await;
    let (pins, outcome_writer) = fixture.parse_assignment();

    assert_watch_denied(reader.check_assignment(pins.clone(), &outcome_writer).await);
    assert!(
        reader.approve_source(&pins.sources[0], FAR_FUTURE_MS).await.is_err(),
        "read-only identity must not publish source grants"
    );
    assert!(
        reader.approve_launch(&pins.launch, FAR_FUTURE_MS).await.is_err(),
        "read-only identity must not publish launch grants"
    );

    launch_issuer.approve_launch(&pins.launch, FAR_FUTURE_MS).await.unwrap();
    assert_watch_denied(reader.check_assignment(pins.clone(), &outcome_writer).await);
    primary_issuer
        .approve_primary(&pins.access, FAR_FUTURE_MS)
        .await
        .unwrap();
    for source in &pins.sources {
        assert_watch_denied(reader.check_assignment(pins.clone(), &outcome_writer).await);
        source_issuer.approve_source(source, FAR_FUTURE_MS).await.unwrap();
    }
    reader
        .check_assignment(pins, &outcome_writer)
        .await
        .expect("five exact live grants must pass the read-only check");
}

#[tokio::test]
async fn assignment_rejects_same_session_grant_splices() {
    let fixture = Fixture::start().await;
    let launch_issuer = fixture.launch_approvals().await;
    let primary_issuer = fixture.primary_approvals().await;
    let source_issuer = fixture.source_approvals().await;
    let reader = fixture.reader_approvals().await;
    let (pins, outcome_writer) = fixture.parse_assignment();
    approve_assignment(&launch_issuer, &primary_issuer, &source_issuer, &pins).await;
    reader.check_assignment(pins.clone(), &outcome_writer).await.unwrap();

    let (other_attempt, _) = fixture.parse_assignment_record("session", "attempt-2");
    approve_assignment(&launch_issuer, &primary_issuer, &source_issuer, &other_attempt).await;
    reader
        .check_assignment(other_attempt.clone(), &outcome_writer)
        .await
        .unwrap();

    let mut spliced = pins.clone();
    spliced.launch = other_attempt.launch.clone();
    assert_watch_denied(reader.check_assignment(spliced, &outcome_writer).await);

    let mut spliced = pins.clone();
    spliced.access = other_attempt.access.clone();
    assert_watch_denied(reader.check_assignment(spliced, &outcome_writer).await);

    let (other_session, _) = fixture.parse_assignment_record("other-session", "attempt-1");
    approve_assignment(&launch_issuer, &primary_issuer, &source_issuer, &other_session).await;
    reader
        .check_assignment(other_session.clone(), &outcome_writer)
        .await
        .unwrap();

    let mut spliced = pins.clone();
    spliced.sources[0] = other_session.sources[0].clone();
    assert_watch_denied(reader.check_assignment(spliced, &outcome_writer).await);

    // The named identities and plan still match, but these two grant
    // IDs point to live decisions issued for each other's principal.
    let mut swapped = pins.clone();
    let [executor, _, writer] = &mut swapped.sources;
    std::mem::swap(&mut executor.grant_id, &mut writer.grant_id);
    swapped.validate_principals(&outcome_writer).unwrap();
    assert_watch_denied(reader.check_assignment(swapped, &outcome_writer).await);

    let mut rotated = pins.clone();
    rotated.sources.rotate_left(1);
    reader
        .check_assignment(rotated, &outcome_writer)
        .await
        .expect("named principals match regardless of source order");
}

#[tokio::test]
async fn assignment_revocation_blocks_the_combined_check() {
    let fixture = Fixture::start().await;
    let launch_issuer = fixture.launch_approvals().await;
    let primary_issuer = fixture.primary_approvals().await;
    let source_issuer = fixture.source_approvals().await;
    let reader = fixture.reader_approvals().await;
    for session in [
        "revoked-launch",
        "revoked-primary",
        "revoked-executor",
        "revoked-reader",
        "revoked-writer",
    ] {
        let (pins, outcome_writer) = fixture.parse_assignment_record(session, "attempt-1");
        let (launch, primary, revisions) =
            approve_assignment(&launch_issuer, &primary_issuer, &source_issuer, &pins).await;
        reader.check_assignment(pins.clone(), &outcome_writer).await.unwrap();
        match session {
            "revoked-launch" => launch_issuer.revoke_launch(&pins.launch, launch).await.unwrap(),
            "revoked-primary" => primary_issuer.revoke_primary(&pins.access, primary).await.unwrap(),
            _ => {
                let index = match session {
                    "revoked-executor" => 0,
                    "revoked-reader" => 1,
                    "revoked-writer" => 2,
                    _ => unreachable!(),
                };
                source_issuer
                    .revoke_source(&pins.sources[index], revisions[index])
                    .await
                    .unwrap();
            }
        }
        assert_watch_closed(reader.check_assignment(pins, &outcome_writer).await);
    }
}
