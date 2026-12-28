#![allow(clippy::unwrap_used)]
use crate::{
    PeerAccess, PeerCatalog, PeerOperation, WorkLimit,
    managed_policy::{ManagedPeerPolicy, ManagedPeerPolicyError},
};
use chrono::{TimeZone, Utc};
use sha2::Digest as _;
use trogon_decider::evaluate_decision;
use trogon_decider_runtime::{CommandAuthorizer, CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_peer::{
    AcknowledgeBatch, Attach, AttachmentRef, AuthoritativeReceipt, BatchId, CallerId, CollaborationRef, ConnectorId,
    Detach, DisposeMessage, Enroll, EnrollmentIdentity, Heartbeat, IdempotencyKey, InstallationId, IntakeMessage,
    MessageId, NativeSessionId, PeerDisplayName, PeerObservation, PrepareBatch, ReserveTurn, SealedContentRef,
    SendMessage, SettleMessage, TenantId, TerminalDisposition, TrustedBatchPlan, TrustedContent, TrustedPeerOwner,
};
use trogonai_proto::peers::v1alpha1 as proto;

fn owner(caller: &str) -> TrustedPeerOwner {
    TrustedPeerOwner::new(TenantId::new("tenant").unwrap(), CallerId::new(caller).unwrap())
}

fn identity(caller: &str, session: &str) -> EnrollmentIdentity {
    EnrollmentIdentity::new(
        owner(caller),
        InstallationId::new("installation").unwrap(),
        NativeSessionId::new(session).unwrap(),
    )
}

fn collaboration() -> CollaborationRef {
    CollaborationRef::new("team-checkout").unwrap()
}

fn principal_for(identity: &EnrollmentIdentity) -> CommandPrincipal {
    CommandPrincipal::new(
        PrincipalKind::Agent,
        PrincipalId::new(identity.owner().caller().as_str()).unwrap(),
    )
}

fn attachment(identity: &EnrollmentIdentity) -> AttachmentRef {
    AttachmentRef::new(identity.peer_id().clone(), ConnectorId::new("connector").unwrap(), 1).unwrap()
}

fn time() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
}

fn content() -> TrustedContent {
    let stored = b"payload-body";
    TrustedContent::from_sealed_port(
        SealedContentRef::new(proto::ClaimCheck {
            storage_ref: proto::StorageLocator {
                value: Some("sealed".into()),
            }
            .into(),
            digest: proto::Digest {
                algorithm: Some("sha256".into()),
                value: Some(sha2::Sha256::digest(stored).to_vec()),
            }
            .into(),
        })
        .unwrap(),
        stored.len() as u32,
        vec![7; 32],
    )
    .unwrap()
}

fn policy(self_identity: EnrollmentIdentity, destinations: &[EnrollmentIdentity]) -> ManagedPeerPolicy {
    let mut visible = destinations
        .iter()
        .map(|identity| identity.peer_id().clone())
        .collect::<Vec<_>>();
    visible.push(self_identity.peer_id().clone());
    ManagedPeerPolicy::new(self_identity, collaboration(), visible).unwrap()
}

fn run_enroll(identity: &EnrollmentIdentity) -> trogon_peer::PeerState {
    evaluate_decision(
        trogon_peer::commands::state::initial_state(),
        &Enroll::new(
            identity.clone(),
            ConnectorId::new("connector").unwrap(),
            collaboration(),
            PeerDisplayName::new("Peer").unwrap(),
            time(),
        ),
    )
    .unwrap()
    .0
}

fn accepted(sender: &EnrollmentIdentity, recipient: &EnrollmentIdentity) -> trogon_peer::AcceptedMessage {
    let send = SendMessage::new(
        sender.owner().clone(),
        attachment(sender),
        IdempotencyKey::new("key").unwrap(),
        MessageId::new("message_1").unwrap(),
        recipient.peer_id().clone(),
        collaboration(),
        content(),
        None,
        time() + chrono::Duration::seconds(1),
    );
    let state = evaluate_decision(run_enroll(sender), &send).unwrap().0;
    trogon_peer::AcceptedMessage::from_sender_history(&state, &MessageId::new("message_1").unwrap()).unwrap()
}

#[test]
fn rejects_duplicate_visible_peers() {
    let alice = identity("alice", "session-a");
    let peer = alice.peer_id().clone();
    let error = ManagedPeerPolicy::new(alice, collaboration(), vec![peer.clone(), peer]).unwrap_err();
    assert_eq!(error, ManagedPeerPolicyError::DuplicateVisiblePeer);
}

#[test]
fn enroll_allows_empty_visible_on_initial_team_membership() {
    let alice = identity("alice", "session-a");
    let permit = ManagedPeerPolicy::new(alice.clone(), collaboration(), Vec::new()).unwrap();
    assert!(permit.visible().is_empty());
    let principal = principal_for(&alice);
    let enroll = Enroll::new(
        alice.clone(),
        ConnectorId::new("connector").unwrap(),
        collaboration(),
        PeerDisplayName::new("Alice").unwrap(),
        time(),
    );
    assert!(CommandAuthorizer::authorize(&permit, &principal, &enroll).is_ok());
    let attach = Attach::new(alice, ConnectorId::new("connector").unwrap(), collaboration(), time());
    assert!(CommandAuthorizer::authorize(&permit, &principal, &attach).is_ok());
}

#[test]
fn enroll_and_attach_require_exact_identity_and_collaboration() {
    let alice = identity("alice", "session-a");
    let permit = ManagedPeerPolicy::new(alice.clone(), collaboration(), Vec::new()).unwrap();
    let principal = principal_for(&alice);
    let enroll = Enroll::new(
        alice.clone(),
        ConnectorId::new("connector").unwrap(),
        collaboration(),
        PeerDisplayName::new("Alice").unwrap(),
        time(),
    );
    assert!(CommandAuthorizer::authorize(&permit, &principal, &enroll).is_ok());

    let foreign = Enroll::new(
        identity("alice", "other-session"),
        ConnectorId::new("connector").unwrap(),
        collaboration(),
        PeerDisplayName::new("Alice").unwrap(),
        time(),
    );
    assert!(CommandAuthorizer::authorize(&permit, &principal, &foreign).is_err());

    let wrong_team = Enroll::new(
        alice.clone(),
        ConnectorId::new("connector").unwrap(),
        CollaborationRef::new("other-team").unwrap(),
        PeerDisplayName::new("Alice").unwrap(),
        time(),
    );
    assert!(CommandAuthorizer::authorize(&permit, &principal, &wrong_team).is_err());

    let attach = Attach::new(alice, ConnectorId::new("connector").unwrap(), collaboration(), time());
    assert!(CommandAuthorizer::authorize(&permit, &principal, &attach).is_ok());
}

#[test]
fn heartbeat_and_detach_bind_current_peer_only() {
    let alice = identity("alice", "session-a");
    let bob = identity("bob", "session-b");
    let permit = policy(alice.clone(), std::slice::from_ref(&bob));
    let principal = principal_for(&alice);
    let observation = PeerObservation::new(proto::PeerAvailability::PEER_AVAILABILITY_READY, None, None, None).unwrap();
    let heartbeat = Heartbeat::new(alice.owner().clone(), attachment(&alice), observation, time());
    assert!(CommandAuthorizer::authorize(&permit, &principal, &heartbeat).is_ok());

    let foreign = Heartbeat::new(
        alice.owner().clone(),
        AttachmentRef::new(bob.peer_id().clone(), ConnectorId::new("connector").unwrap(), 1).unwrap(),
        PeerObservation::new(proto::PeerAvailability::PEER_AVAILABILITY_READY, None, None, None).unwrap(),
        time(),
    );
    assert!(CommandAuthorizer::authorize(&permit, &principal, &foreign).is_err());

    let detach = Detach::new(alice.owner().clone(), attachment(&alice), time());
    assert!(CommandAuthorizer::authorize(&permit, &principal, &detach).is_ok());
}

#[test]
fn send_allows_visible_destination_and_denies_others() {
    let alice = identity("alice", "session-a");
    let bob = identity("bob", "session-b");
    let carol = identity("carol", "session-c");
    let permit = policy(alice.clone(), std::slice::from_ref(&bob));
    let principal = principal_for(&alice);
    let allowed = SendMessage::new(
        alice.owner().clone(),
        attachment(&alice),
        IdempotencyKey::new("key").unwrap(),
        MessageId::new("message_1").unwrap(),
        bob.peer_id().clone(),
        collaboration(),
        content(),
        None,
        time(),
    );
    assert!(CommandAuthorizer::authorize(&permit, &principal, &allowed).is_ok());

    let denied = SendMessage::new(
        alice.owner().clone(),
        attachment(&alice),
        IdempotencyKey::new("key-2").unwrap(),
        MessageId::new("message_2").unwrap(),
        carol.peer_id().clone(),
        collaboration(),
        content(),
        None,
        time(),
    );
    assert!(CommandAuthorizer::authorize(&permit, &principal, &denied).is_err());
}

#[test]
fn peer_access_reads_visible_peers_and_owns_current_operations() {
    let alice = identity("alice", "session-a");
    let bob = identity("bob", "session-b");
    let carol = identity("carol", "session-c");
    let permit = policy(alice.clone(), std::slice::from_ref(&bob));
    let principal = principal_for(&alice);

    assert!(
        CommandAuthorizer::authorize(
            &permit,
            &principal,
            &PeerAccess::new(alice.owner().clone(), alice.peer_id().clone(), PeerOperation::Send)
        )
        .is_ok()
    );
    assert!(
        CommandAuthorizer::authorize(
            &permit,
            &principal,
            &PeerAccess::new(alice.owner().clone(), bob.peer_id().clone(), PeerOperation::ReadPeer)
        )
        .is_ok()
    );
    assert!(
        CommandAuthorizer::authorize(
            &permit,
            &principal,
            &PeerAccess::new(alice.owner().clone(), carol.peer_id().clone(), PeerOperation::ReadPeer)
        )
        .is_err()
    );
    assert!(
        CommandAuthorizer::authorize(
            &permit,
            &principal,
            &PeerAccess::new(alice.owner().clone(), bob.peer_id().clone(), PeerOperation::Send)
        )
        .is_err()
    );
}

#[test]
fn intake_and_dispose_authorize_sender_acting_for_visible_recipient() {
    let alice = identity("alice", "session-a");
    let bob = identity("bob", "session-b");
    let carol = identity("carol", "session-c");
    let permit = policy(alice.clone(), std::slice::from_ref(&bob));
    let principal = principal_for(&alice);
    let evidence = accepted(&alice, &bob);
    assert!(CommandAuthorizer::authorize(&permit, &principal, &IntakeMessage::new(evidence.clone(), time())).is_ok());
    assert!(
        CommandAuthorizer::authorize(
            &permit,
            &principal,
            &DisposeMessage::new(evidence, TerminalDisposition::Unavailable, time())
        )
        .is_ok()
    );

    let foreign = accepted(&alice, &carol);
    let foreign_permit = ManagedPeerPolicy::new(
        alice.clone(),
        collaboration(),
        vec![alice.peer_id().clone(), bob.peer_id().clone()],
    )
    .unwrap();
    assert!(CommandAuthorizer::authorize(&foreign_permit, &principal, &IntakeMessage::new(foreign, time())).is_err());
}

#[test]
fn prepare_acknowledge_and_settle_bind_current_peer() {
    let alice = identity("alice", "session-a");
    let bob = identity("bob", "session-b");
    let permit = policy(alice.clone(), std::slice::from_ref(&bob));
    let principal = principal_for(&alice);
    let prepare = PrepareBatch::new(
        alice.owner().clone(),
        attachment(&alice),
        BatchId::new("batch").unwrap(),
        TrustedBatchPlan::from_renderer(vec![MessageId::new("message_1").unwrap()], 32).unwrap(),
        time(),
    );
    assert!(CommandAuthorizer::authorize(&permit, &principal, &prepare).is_ok());

    let reserve = ReserveTurn::new(
        alice.owner().clone(),
        attachment(&alice),
        MessageId::new("message_1").unwrap(),
        time(),
    );
    assert!(CommandAuthorizer::authorize(&permit, &principal, &reserve).is_ok());

    let acknowledge = AcknowledgeBatch::new(
        alice.owner().clone(),
        attachment(&alice),
        BatchId::new("batch").unwrap(),
        time(),
    );
    assert!(CommandAuthorizer::authorize(&permit, &principal, &acknowledge).is_ok());

    let evidence = accepted(&alice, &bob);
    let recipient_state = evaluate_decision(
        run_enroll(&bob),
        &DisposeMessage::new(
            evidence,
            TerminalDisposition::Unavailable,
            time() + chrono::Duration::seconds(2),
        ),
    )
    .unwrap()
    .0;
    let receipt =
        AuthoritativeReceipt::from_recipient_history(&recipient_state, &MessageId::new("message_1").unwrap()).unwrap();
    let settle = SettleMessage::new(alice.peer_id().clone(), receipt.clone());
    assert!(CommandAuthorizer::authorize(&permit, &principal, &settle).is_ok());

    let foreign_settle = SettleMessage::new(bob.peer_id().clone(), receipt);
    assert!(CommandAuthorizer::authorize(&permit, &principal, &foreign_settle).is_err());
}

#[tokio::test]
async fn catalog_pages_sorted_visible_peers_for_matching_scope() {
    let alice = identity("alice", "session-a");
    let bob = identity("bob", "session-b");
    let carol = identity("carol", "session-c");
    let permit = policy(alice.clone(), &[carol.clone(), bob.clone()]);
    let scope = PeerAccess::new(alice.owner().clone(), alice.peer_id().clone(), PeerOperation::Roster);
    let page = PeerCatalog::page(&permit, &scope, &collaboration(), None, WorkLimit::new(2).unwrap())
        .await
        .unwrap();
    assert_eq!(page.len(), 2);
    assert!(page.windows(2).all(|pair| pair[0].as_str() < pair[1].as_str()));
    assert!(
        page.iter()
            .all(|peer| permit.is_visible(peer) || peer == alice.peer_id())
    );

    let denied = PeerCatalog::page(
        &permit,
        &scope,
        &CollaborationRef::new("other").unwrap(),
        None,
        WorkLimit::new(8).unwrap(),
    )
    .await;
    assert!(denied.is_err());
}
