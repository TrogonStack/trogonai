use buffa::MessageField;
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, CredentialOperationId, ProjectResourceParent,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{
    CustodyOperationClaimed, CustodyOperationRef, custody_operation_event,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionAccepted, AcquisitionId, AcquisitionRef, acquisition_event,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;

fn acquisition_ref() -> AcquisitionRef {
    AcquisitionRef {
        tenant_id: MessageField::some(NodeId {
            value: "node-tenant".to_owned(),
        }),
        resource_parent: MessageField::some(ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: "execution".to_owned(),
            }),
        }),
        acquisition_id: MessageField::some(AcquisitionId { sha256: vec![9; 32] }),
    }
}

#[test]
fn acquisition_event_round_trips() {
    let event = AcquisitionEvent::from_event(acquisition_event::Event::Accepted(Box::new(AcquisitionAccepted {
        acquisition_ref: MessageField::some(acquisition_ref()),
        acceptance: Default::default(),
    })));
    let encoded = event.encode().expect("encode");
    let event_type = event.event_type().expect("type");
    let decoded = AcquisitionEvent::decode(EventData::new(event_type, &encoded)).expect("decode");
    assert_eq!(decoded, EventDecodeOutcome::Decoded(event));
}

#[test]
fn custody_event_round_trips_the_whole_envelope() {
    let operation = CustodyOperationRef {
        acquisition_ref: MessageField::some(acquisition_ref()),
        credential_operation_id: MessageField::some(CredentialOperationId {
            value: "custody-1".to_owned(),
        }),
    };
    let event = CustodyOperationEventEnvelope::from_parts(
        operation.clone(),
        custody_operation_event::Event::Claimed(Box::new(CustodyOperationClaimed {
            correlation_id: MessageField::some(AuditCorrelationId {
                value: "audit-1".to_owned(),
            }),
        })),
    );
    let encoded = event.encode().expect("encode");
    let event_type = event.event_type().expect("type");
    let decoded = CustodyOperationEventEnvelope::decode(EventData::new(event_type, &encoded)).expect("decode");
    let EventDecodeOutcome::Decoded(decoded) = decoded else {
        panic!("expected decoded");
    };
    assert_eq!(decoded.as_proto().operation.as_option(), Some(&operation));
    assert_eq!(decoded, event);
}

#[test]
fn unknown_event_types_are_skipped() {
    let decoded = AcquisitionEvent::decode(EventData::new("example.unknown", &[])).expect("decode");
    assert_eq!(decoded, EventDecodeOutcome::Skipped);
    let decoded = CustodyOperationEventEnvelope::decode(EventData::new("example.unknown", &[])).expect("decode");
    assert_eq!(decoded, EventDecodeOutcome::Skipped);
}

#[test]
fn missing_event_payloads_are_rejected() {
    let event = AcquisitionEvent::default();
    assert!(matches!(event.encode(), Err(BrokerEventPayloadError::MissingEvent)));
    assert!(matches!(event.event_type(), Err(BrokerEventPayloadError::MissingEvent)));
}
