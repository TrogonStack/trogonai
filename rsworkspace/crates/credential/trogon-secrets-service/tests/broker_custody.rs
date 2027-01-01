#![allow(clippy::expect_used)]

use buffa::MessageField;
use trogon_decider::{DecisionError, Evolve};
use trogon_decider_testing::evaluate_decision;
use trogon_secrets_service::broker::codec::CustodyOperationEventEnvelope as CustodyOperationEvent;
use trogon_secrets_service::broker::custody::{
    CustodyOperationCommandError, CustodyOperationEvolveError, CustodyOperationState, CustodyOperationTerminalReason,
    RecordCustodyOutcomeUnknown, RecordCustodySucceeded, ReserveConsumptiveExchange,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, CredentialOperationId,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{
    CustodyOperationClaimed, CustodyOperationRef, custody_operation_event, custody_operation_receipt,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquiredAccessMetadata, AcquisitionFailure, AcquisitionFailureReason,
};

fn operation() -> CustodyOperationRef {
    CustodyOperationRef {
        acquisition_ref: MessageField::some(trogonai_credential_broker_proto::v1alpha1::AcquisitionRef {
            tenant_id: MessageField::some(trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId {
                value: "node-tenant".to_owned(),
            }),
            resource_parent: MessageField::some(
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProjectResourceParent {
                    project_id: MessageField::some(
                        trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId {
                            value: "execution".to_owned(),
                        },
                    ),
                },
            ),
            acquisition_id: MessageField::some(trogonai_credential_broker_proto::v1alpha1::AcquisitionId {
                sha256: vec![3; 32],
            }),
        }),
        credential_operation_id: MessageField::some(CredentialOperationId {
            value: "custody-1".to_owned(),
        }),
    }
}

fn claimed() -> CustodyOperationEvent {
    CustodyOperationEvent::from_parts(
        operation(),
        custody_operation_event::Event::Claimed(Box::new(CustodyOperationClaimed {
            correlation_id: MessageField::some(AuditCorrelationId {
                value: "audit-1".to_owned(),
            }),
        })),
    )
}

#[test]
fn folds_claim_links_reservation_and_success() {
    let state = CustodyOperationState::default().evolve(&claimed()).expect("claimed");
    let operation_buffer = |state: &CustodyOperationState| {
        state
            .operation_ref()
            .expect("operation")
            .credential_operation_id
            .value
            .as_ptr()
    };
    let original = operation_buffer(&state);
    let state = state
        .evolve(&CustodyOperationEvent::from_parts(
            operation(),
            custody_operation_event::Event::ConsumptiveExchangeReserved(Box::default()),
        ))
        .expect("reserved")
        .evolve(&CustodyOperationEvent::from_parts(
            operation(),
            custody_operation_event::Event::OutcomeUnknown(Box::default()),
        ))
        .expect("unknown");
    assert_eq!(operation_buffer(&state), original);
    assert!(trogon_decider_testing::terminal_reason(&state).is_none());
    let state = state
        .evolve(&CustodyOperationEvent::from_parts(
            operation(),
            custody_operation_event::Event::Succeeded(Box::new(AcquiredAccessMetadata {
                credential_generation: 2,
                ..Default::default()
            })),
        ))
        .expect("succeeded");
    assert_eq!(operation_buffer(&state), original);
    assert_eq!(
        trogon_decider_testing::terminal_reason(&state),
        Some(CustodyOperationTerminalReason::Succeeded)
    );
    let receipt = state.receipt().expect("receipt");
    assert!(matches!(
        receipt.settlement,
        Some(custody_operation_receipt::Settlement::Succeeded(_))
    ));
}

#[test]
fn unknown_custody_can_settle_once_but_cannot_reserve_an_exchange() {
    let state = CustodyOperationState::default().evolve(&claimed()).expect("claimed");
    let unknown = RecordCustodyOutcomeUnknown {
        stream_id: "custody".to_owned(),
        operation: operation(),
    };
    let (state, _) = evaluate_decision(state, &unknown).expect("unknown");
    let reserve = ReserveConsumptiveExchange {
        stream_id: unknown.stream_id.clone(),
        operation: operation(),
    };
    assert!(matches!(
        evaluate_decision(state.clone(), &reserve),
        Err(DecisionError::Rejected(CustodyOperationCommandError::WrongState))
    ));
    let settle = RecordCustodySucceeded {
        stream_id: unknown.stream_id,
        operation: operation(),
        access_metadata: AcquiredAccessMetadata::default(),
    };
    let (state, _) = evaluate_decision(state, &settle).expect("settled");
    assert!(matches!(
        evaluate_decision(state, &settle),
        Err(DecisionError::Terminal {
            reason: CustodyOperationTerminalReason::Succeeded,
            ..
        })
    ));
}

#[test]
fn rejects_a_second_claim_and_events_before_claim() {
    assert_eq!(
        CustodyOperationState::default().evolve(&CustodyOperationEvent::from_parts(
            operation(),
            custody_operation_event::Event::OutcomeUnknown(Box::default()),
        )),
        Err(CustodyOperationEvolveError::MissingGenesis)
    );
    let state = CustodyOperationState::default().evolve(&claimed()).expect("claimed");
    assert_eq!(
        state.evolve(&claimed()),
        Err(CustodyOperationEvolveError::UnexpectedClaim)
    );
}

#[test]
fn rejects_events_after_terminal_settlement() {
    let failed = CustodyOperationEvent::from_parts(
        operation(),
        custody_operation_event::Event::Failed(Box::new(AcquisitionFailure {
            reason: AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_PROVIDER_REFUSED.into(),
            retry_after: Default::default(),
        })),
    );
    let state = CustodyOperationState::default()
        .evolve(&claimed())
        .expect("claimed")
        .evolve(&failed)
        .expect("failed");
    assert_eq!(
        trogon_decider_testing::terminal_reason(&state),
        Some(CustodyOperationTerminalReason::Failed)
    );
    assert_eq!(
        state.evolve(&CustodyOperationEvent::from_parts(
            operation(),
            custody_operation_event::Event::Succeeded(Box::default()),
        )),
        Err(CustodyOperationEvolveError::InvalidTransition)
    );
}

#[test]
fn rejects_a_different_operation_reference() {
    let state = CustodyOperationState::default().evolve(&claimed()).expect("claimed");
    let mut other = operation();
    other.credential_operation_id = MessageField::some(CredentialOperationId {
        value: "other".to_owned(),
    });
    assert_eq!(
        state.evolve(&CustodyOperationEvent::from_parts(
            other,
            custody_operation_event::Event::OutcomeUnknown(Box::default()),
        )),
        Err(CustodyOperationEvolveError::ScopeMismatch)
    );
}
