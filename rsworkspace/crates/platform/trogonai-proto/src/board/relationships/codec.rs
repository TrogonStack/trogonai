use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{RelationshipEventCase, state_v1, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RelationshipStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type RelationshipEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::RelationshipEvent {
    /// Stable public kind string used by feeds and API projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", relationship_event_kind)
    }

    pub fn endpoints(&self) -> (&str, &str) {
        match self.event.as_ref() {
            Some(RelationshipEventCase::Relocated(event)) => (&event.previous_issue_id, &event.current_issue_id),
            Some(RelationshipEventCase::RelatedAdded(event)) => (&event.issue_id, &event.other_issue_id),
            Some(RelationshipEventCase::RelatedRemoved(event)) => (&event.issue_id, &event.other_issue_id),
            Some(RelationshipEventCase::ChildPlaced(event)) => (&event.child_issue_id, &event.parent_issue_id),
            Some(RelationshipEventCase::ChildRemoved(event)) => (&event.child_issue_id, &event.parent_issue_id),
            Some(RelationshipEventCase::DependencyAdded(event)) => (&event.blocked_issue_id, &event.blocker_issue_id),
            Some(RelationshipEventCase::DependencyRemoved(event)) => (&event.blocked_issue_id, &event.blocker_issue_id),
            Some(RelationshipEventCase::TransferDecided(_)) | None => ("", ""),
        }
    }

    pub fn affected(&self) -> Vec<&str> {
        let Some(event) = self.event.as_ref() else {
            return Vec::new();
        };
        if let RelationshipEventCase::TransferDecided(receipt) = event {
            return receipt.applied.iter().flat_map(Self::affected).collect();
        }
        let (issue, related) = self.endpoints();
        let mut ids = vec![issue, related];
        if let RelationshipEventCase::ChildPlaced(event) = event {
            ids.extend(event.previous_parent_issue_id.as_deref());
            ids.extend(event.before_issue_id.as_deref());
        }
        ids
    }
}

pub const fn relationship_event_kind(event: &RelationshipEventCase) -> &'static str {
    match event {
        RelationshipEventCase::Relocated(_) => "issue.relocated",
        RelationshipEventCase::RelatedAdded(_) => "issue.related_added",
        RelationshipEventCase::RelatedRemoved(_) => "issue.related_removed",
        RelationshipEventCase::ChildPlaced(_) => "issue.child_placed",
        RelationshipEventCase::ChildRemoved(_) => "issue.child_removed",
        RelationshipEventCase::DependencyAdded(_) => "issue.dependency_added",
        RelationshipEventCase::DependencyRemoved(_) => "issue.dependency_removed",
        RelationshipEventCase::TransferDecided(_) => "issue.transfer_relationship_decided",
    }
}

impl EventEncode for v1::RelationshipEvent {
    type Error = RelationshipEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_relationship_event_case)
            .ok_or(RelationshipEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::RelationshipEvent {
    type Error = RelationshipEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match decode_relationship_event_case(event)? {
            Some(event) => Ok(EventDecodeOutcome::Decoded(v1::RelationshipEvent {
                event: Some(event),
            })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}

impl EventType for v1::RelationshipEvent {
    type Error = RelationshipEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(relationship_event_case_type)
            .ok_or(RelationshipEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::RelationshipEvent {}

impl StateSnapshot for state_v1::IssueGraphSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::IssueGraphSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::IssueGraphSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::IssueGraphSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::IssueGraphSnapshot {
    type Error = RelationshipStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(RelationshipStateSnapshotPayloadError)
    }
}

fn encode_relationship_event_case(event: &RelationshipEventCase) -> Vec<u8> {
    match event {
        RelationshipEventCase::Relocated(inner) => inner.encode_to_vec(),
        RelationshipEventCase::RelatedAdded(inner) => inner.encode_to_vec(),
        RelationshipEventCase::RelatedRemoved(inner) => inner.encode_to_vec(),
        RelationshipEventCase::ChildPlaced(inner) => inner.encode_to_vec(),
        RelationshipEventCase::ChildRemoved(inner) => inner.encode_to_vec(),
        RelationshipEventCase::DependencyAdded(inner) => inner.encode_to_vec(),
        RelationshipEventCase::DependencyRemoved(inner) => inner.encode_to_vec(),
        RelationshipEventCase::TransferDecided(inner) => inner.encode_to_vec(),
    }
}

fn decode_relationship_event_case(
    event: EventData<'_>,
) -> Result<Option<RelationshipEventCase>, RelationshipEventPayloadError> {
    let Some(event) = decode_event_case::<v1::Relocated, RelationshipEventCase>(&event)
        .or_else(|| decode_event_case::<v1::RelatedAdded, RelationshipEventCase>(&event))
        .or_else(|| decode_event_case::<v1::RelatedRemoved, RelationshipEventCase>(&event))
        .or_else(|| decode_event_case::<v1::ChildPlaced, RelationshipEventCase>(&event))
        .or_else(|| decode_event_case::<v1::ChildRemoved, RelationshipEventCase>(&event))
        .or_else(|| decode_event_case::<v1::DependencyAdded, RelationshipEventCase>(&event))
        .or_else(|| decode_event_case::<v1::DependencyRemoved, RelationshipEventCase>(&event))
        .or_else(|| decode_event_case::<v1::TransferRelationshipDecision, RelationshipEventCase>(&event))
    else {
        return Ok(None);
    };

    event.map(Some).map_err(RelationshipEventPayloadError::Decode)
}

fn relationship_event_case_type(event: &RelationshipEventCase) -> &'static str {
    match event {
        RelationshipEventCase::Relocated(_) => event_type::<v1::Relocated>(),
        RelationshipEventCase::RelatedAdded(_) => event_type::<v1::RelatedAdded>(),
        RelationshipEventCase::RelatedRemoved(_) => event_type::<v1::RelatedRemoved>(),
        RelationshipEventCase::ChildPlaced(_) => event_type::<v1::ChildPlaced>(),
        RelationshipEventCase::ChildRemoved(_) => event_type::<v1::ChildRemoved>(),
        RelationshipEventCase::DependencyAdded(_) => event_type::<v1::DependencyAdded>(),
        RelationshipEventCase::DependencyRemoved(_) => event_type::<v1::DependencyRemoved>(),
        RelationshipEventCase::TransferDecided(_) => event_type::<v1::TransferRelationshipDecision>(),
    }
}

#[cfg(test)]
mod tests;
