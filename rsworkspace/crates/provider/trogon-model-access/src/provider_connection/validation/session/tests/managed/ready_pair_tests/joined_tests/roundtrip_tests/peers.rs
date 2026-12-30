//! Attached and supervised peer wrappers shared by the roundtrip scenarios.

use super::*;
use crate::provider_connection::session_rpc::{ManagedAssignment, SessionStorage};
use trogon_sealing::{
    DataKeyRef, LeaseForOpen, LeaseForSeal, OpenLease, SealLease, SealingUnits, SeriesId, ShareWraps,
};
#[derive(Clone)]
pub(super) enum CompletionAccess {
    Local(turn::CompletionsAuthority),
    Monitored(Arc<crate::provider_connection::validation::session::PrimaryCompletionJournal>),
}

// Withdraw and immediately restore model approval during a successful
// decrypt. An operation that reacquires its lease after the read would
// incorrectly accept this record.
struct ChangeDuringOpen<K> {
    keys: K,
    approval: tokio::sync::watch::Sender<bool>,
}

impl<K: LeaseForSeal> LeaseForSeal for ChangeDuringOpen<K> {
    type Error = K::Error;
    async fn lease_for_seal(&self, series: &SeriesId, units: SealingUnits) -> Result<SealLease, Self::Error> {
        self.keys.lease_for_seal(series, units).await
    }
}

impl<K: LeaseForOpen> LeaseForOpen for ChangeDuringOpen<K> {
    type Error = K::Error;
    async fn lease_for_open(&self, key: &DataKeyRef, wraps: &ShareWraps) -> Result<OpenLease, Self::Error> {
        let lease = self.keys.lease_for_open(key, wraps).await?;
        self.approval.send(false).unwrap();
        self.approval.send(true).unwrap();
        Ok(lease)
    }
}

pub(super) async fn reopen(
    js: &async_nats::jetstream::Context,
    tenant: trogon_secrets_client::TenantAccount,
    keys: impl LeaseForSeal + LeaseForOpen,
    grant: Option<tokio::sync::watch::Sender<bool>>,
) -> SenderRecoveryJournal {
    match grant {
        Some(approval) => SenderRecoveryJournal::open(js, tenant, Arc::new(ChangeDuringOpen { keys, approval }))
            .await
            .unwrap(),
        None => SenderRecoveryJournal::open(js, tenant, Arc::new(keys)).await.unwrap(),
    }
}

pub(super) async fn pending_reply(host: &Host) -> trogonai_proto::teams::HandoffActivity {
    let page = host.activity().await.unwrap();
    assert_eq!(page.entries.len(), 2);
    let reply = page.entries.into_iter().find(|entry| entry.reply_to.is_some()).unwrap();
    assert_eq!(reply.reserved_turns, Some(1));
    assert_eq!(reply.status.as_deref(), Some("prepared"));
    reply
}

pub(super) async fn assert_relay_busy(relay: &async_nats::Client, pinned: &PinnedSessionTurn) {
    let (_, active) = guest_handoff::request_turn(relay, pinned, uuid::Uuid::new_v4(), "direct turn")
        .await
        .unwrap();
    let response =
        decode_reply::<RunSessionTurnResponse>(active.headers.as_ref(), &active.payload, ContentType::Protobuf);
    assert!(matches!(response, Err(ReplyError::Service(fault)) if fault.status().code == 8));
}

pub(super) enum PreparedPeer<A, B> {
    // The Gateway must own the watch, writer and attachment until the role finishes.
    Monitored(Box<(SessionStorage, ManagedAssignment<plan::RecoveryOwners>)>),
    Standard(Box<A>),
    Managed(Box<B>),
}

/// Retry only while the lost worker still holds Enrollment.
pub(super) async fn wait_past_enrollment<T>(
    mut attempt: impl AsyncFnMut() -> Result<T, PreissuedSessionReviewError>,
) -> Result<T, PreissuedSessionReviewError> {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let result = attempt().await;
            if !matches!(
                result,
                Err(PreissuedSessionReviewError::Review(TrustedPeerRunError::Enrollment))
            ) {
                break result;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .unwrap()
}

pub(super) fn repeat_connection(source: &PreissuedSessionReview) -> PreissuedSessionReview {
    PreissuedSessionReview {
        broker: source.broker.clone(),
        peer: source.peer.clone(),
        client: source.client.clone(),
        responder: source.responder.clone(),
        acp_prefix: source.acp_prefix.clone(),
        revision: source.revision,
        turn_id: source.turn_id,
    }
}

#[derive(Debug)]
pub(super) enum PairRefusal {
    DuplicateTurn,
    MissingTurn,
    OtherBroker,
    OtherAttempt,
    Recovery,
    OtherInstallation,
}

impl PairRefusal {
    pub(super) fn substitute(
        &self,
        sender: &mut crate::provider_connection::monitored_session_writer::MonitoredHandoff<'_, plan::RecoveryOwners>,
        recipient_turn: uuid::Uuid,
        target: &trogon_team_nats::TrustedTeamSessionRuntime,
    ) {
        let HandoffRole::Sender {
            review,
            journal,
            assignment,
            ..
        } = &mut sender.role
        else {
            unreachable!()
        };
        match self {
            Self::DuplicateTurn => review.turn_id = recipient_turn,
            Self::MissingTurn => review.turn_id = uuid::Uuid::nil(),
            Self::OtherBroker => review.broker = VerifiedBrokerAccount::from_verified("another-account").unwrap(),
            Self::OtherAttempt => sender.assignment.access.attempt.push_str("-other"),
            Self::Recovery => {
                let journal = *journal;
                sender.role = HandoffRole::RecoverSender {
                    journal,
                    connection: SenderReconnect {
                        broker: review.broker.clone(),
                        peer: review.peer.clone(),
                        client: review.client.clone(),
                        acp_prefix: review.acp_prefix.clone(),
                        reviewer: target.clone(),
                    },
                };
            }
            Self::OtherInstallation => {
                let mut other = target.clone();
                other.installation_id = "replaced-installation".into();
                *assignment = DirectAssignment::for_session(&other, "review-installed", "task".into())
                    .unwrap()
                    .when_enrolled();
            }
        }
    }
}
