use buffa::MessageName as _;
use trogonai_proto::peers::v1alpha1 as proto;

/// Maps a committed peer event type to its privacy-safe stage label.
///
/// Only the durable handoff transition types are named. Matching uses the
/// canonical protobuf full names already carried on the event envelope, so the
/// payload is never decoded.
pub(crate) fn peer_stage_for_event_type(event_type: &str) -> Option<&'static str> {
    if event_type == proto::PeerMessageAccepted::FULL_NAME {
        Some("accepted")
    } else if event_type == proto::PeerMessageIntakeRecorded::FULL_NAME {
        Some("intake")
    } else if event_type == proto::PeerBatchPrepared::FULL_NAME {
        Some("prepared")
    } else if event_type == proto::PeerBatchAcknowledged::FULL_NAME {
        Some("application_acknowledged")
    } else if event_type == proto::PeerMessageSettled::FULL_NAME {
        Some("settled")
    } else {
        None
    }
}

pub(crate) fn record_append_confirmed(stage: &'static str) {
    tracing::info!(
        target: "trogon_peer_nats::telemetry",
        { "trogonai.peer.stage" = %stage },
        "peer event append confirmed"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_maps_only_the_durable_handoff_stages() {
        assert_eq!(
            peer_stage_for_event_type(proto::PeerMessageAccepted::FULL_NAME),
            Some("accepted")
        );
        assert_eq!(
            peer_stage_for_event_type(proto::PeerMessageIntakeRecorded::FULL_NAME),
            Some("intake")
        );
        assert_eq!(
            peer_stage_for_event_type(proto::PeerBatchPrepared::FULL_NAME),
            Some("prepared")
        );
        assert_eq!(
            peer_stage_for_event_type(proto::PeerBatchAcknowledged::FULL_NAME),
            Some("application_acknowledged")
        );
        assert_eq!(
            peer_stage_for_event_type(proto::PeerMessageSettled::FULL_NAME),
            Some("settled")
        );
        assert_eq!(peer_stage_for_event_type(proto::PeerEnrolled::FULL_NAME), None);
        assert_eq!(peer_stage_for_event_type(proto::PeerHeartbeatRecorded::FULL_NAME), None);
        assert_eq!(peer_stage_for_event_type(proto::PeerMessageDisposed::FULL_NAME), None);
        assert_eq!(peer_stage_for_event_type("trogonai.peers.v1alpha1.UnknownFact"), None);
        assert_eq!(peer_stage_for_event_type(""), None);
    }
}
