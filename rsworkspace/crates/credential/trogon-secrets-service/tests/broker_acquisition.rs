#![allow(clippy::expect_used, clippy::panic)]

use buffa::MessageField;
use buffa_types::google::protobuf::Empty;
use trogon_decider::{DecisionError, Evolve};
use trogon_decider_testing::evaluate_decision;
use trogon_secrets_service::broker::acquisition::{
    AcquisitionCommandError, AcquisitionEvolveError, AcquisitionState, BrokerAcquisitionTerminalReason,
    RecordReplyOutcomeUnknown, RecordReplyWithheld, ReserveReply, WithholdAwaitingReply,
};
use trogon_secrets_service::broker::codec::AcquisitionEvent;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionGrantRef, CredentialOperationId, ProjectResourceParent, ProxyBindingRef,
};
use trogonai_credential_broker_proto::state::v1alpha1::acquisition::Phase;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquiredAccessMetadata, AcquisitionAcceptance, AcquisitionAccepted, AcquisitionDispatched, AcquisitionFailed,
    AcquisitionFailure, AcquisitionFailureReason, AcquisitionFailureRecord, AcquisitionId, AcquisitionPurpose,
    AcquisitionRef, AcquisitionReplyPublished, AcquisitionReplyReserved, AcquisitionReplyWithheld,
    AcquisitionSucceeded, ConnectorCredentialUse, ReplyWithholdingReason, acquisition_event,
    acquisition_failure_record, acquisition_purpose, connector_credential_use,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

fn project(value: &str) -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: value.to_owned(),
        }),
    }
}

fn acquisition_ref() -> AcquisitionRef {
    AcquisitionRef {
        tenant_id: MessageField::some(NodeId {
            value: "node-tenant".to_owned(),
        }),
        resource_parent: MessageField::some(project("execution")),
        acquisition_id: MessageField::some(AcquisitionId { sha256: vec![7; 32] }),
    }
}

fn acceptance() -> AcquisitionAcceptance {
    AcquisitionAcceptance {
        r#use: MessageField::some(ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: MessageField::some(ConnectionGrantRef {
                        resource_parent: MessageField::some(project("execution")),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ))),
        }),
        invocation_id: MessageField::some(Default::default()),
        correlation_id: MessageField::some(Default::default()),
        request_digest: MessageField::some(Default::default()),
        purpose: MessageField::some(AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }),
        granted_use: MessageField::some(trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse {
            grant_ref: MessageField::some(ConnectionGrantRef {
                resource_parent: MessageField::some(project("execution")),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn operation() -> CredentialOperationId {
    CredentialOperationId {
        value: "custody-1".to_owned(),
    }
}

fn metadata() -> AcquiredAccessMetadata {
    AcquiredAccessMetadata {
        credential_generation: 1,
        ..Default::default()
    }
}

fn accepted() -> AcquisitionEvent {
    AcquisitionEvent::from_event(acquisition_event::Event::Accepted(Box::new(AcquisitionAccepted {
        acquisition_ref: MessageField::some(acquisition_ref()),
        acceptance: MessageField::some(acceptance()),
    })))
}

fn dispatched() -> AcquisitionEvent {
    AcquisitionEvent::from_event(acquisition_event::Event::Dispatched(Box::new(AcquisitionDispatched {
        acquisition_ref: MessageField::some(acquisition_ref()),
        credential_operation_id: MessageField::some(operation()),
    })))
}

fn succeeded() -> AcquisitionEvent {
    AcquisitionEvent::from_event(acquisition_event::Event::Succeeded(Box::new(AcquisitionSucceeded {
        acquisition_ref: MessageField::some(acquisition_ref()),
        credential_operation_id: MessageField::some(operation()),
        access_metadata: MessageField::some(metadata()),
    })))
}

#[test]
fn folds_the_full_success_and_publication_path() {
    let state = AcquisitionState::default()
        .evolve(&accepted())
        .expect("accepted")
        .evolve(&dispatched())
        .expect("dispatched");
    let Some(Phase::Dispatched(operation)) = state.present().and_then(|current| current.phase.as_ref()) else {
        panic!("expected dispatch");
    };
    let original = operation.value.as_ptr();
    let state = state.evolve(&succeeded()).expect("succeeded");
    assert!(trogon_decider_testing::terminal_reason(&state).is_none());
    let AcquisitionState::Present(acquisition) = &state else {
        panic!("expected a present acquisition");
    };
    let Some(Phase::Succeeded(success)) = acquisition.phase.as_ref() else {
        panic!("expected success");
    };
    assert_eq!(success.credential_operation_id.value.as_ptr(), original);

    let state = state
        .evolve(&AcquisitionEvent::from_event(acquisition_event::Event::ReplyReserved(
            Box::new(AcquisitionReplyReserved {
                acquisition_ref: MessageField::some(acquisition_ref()),
            }),
        )))
        .expect("reserved");
    assert!(trogon_decider_testing::terminal_reason(&state).is_none());
    let state = state
        .evolve(&AcquisitionEvent::from_event(acquisition_event::Event::ReplyPublished(
            Box::new(AcquisitionReplyPublished {
                acquisition_ref: MessageField::some(acquisition_ref()),
            }),
        )))
        .expect("published");
    assert_eq!(
        trogon_decider_testing::terminal_reason(&state),
        Some(BrokerAcquisitionTerminalReason::ReplyPublished)
    );
    let Some(Phase::Succeeded(success)) = state.present().and_then(|current| current.phase.as_ref()) else {
        panic!("expected a published acquisition");
    };
    assert_eq!(success.credential_operation_id.value.as_ptr(), original);

    let status = state.status().expect("status");
    let custody = status.custody.expect("custody");
    let trogonai_credential_broker_proto::v1alpha1::acquisition_status::Custody::Succeeded(completed) = custody else {
        panic!("expected success status");
    };
    assert!(matches!(
        completed.reply.publication,
        Some(trogonai_credential_broker_proto::v1alpha1::acquisition_reply_status::Publication::Published(_))
    ));
}

#[test]
fn an_unknown_publication_outcome_ends_the_acquisition() {
    let state = AcquisitionState::default()
        .evolve(&accepted())
        .expect("accepted")
        .evolve(&dispatched())
        .expect("dispatched")
        .evolve(&succeeded())
        .expect("succeeded");
    let reserve = ReserveReply {
        stream_id: "acquisition".to_owned(),
        acquisition_ref: acquisition_ref(),
    };
    let (state, _) = evaluate_decision(state, &reserve).expect("reserve reply");
    let unknown = RecordReplyOutcomeUnknown {
        stream_id: reserve.stream_id.clone(),
        acquisition_ref: reserve.acquisition_ref.clone(),
    };
    let (state, _) = evaluate_decision(state, &unknown).expect("record unknown publication");
    assert_eq!(
        trogon_decider_testing::terminal_reason(&state),
        Some(BrokerAcquisitionTerminalReason::ReplyOutcomeUnknown)
    );
    assert!(matches!(
        evaluate_decision(state, &reserve),
        Err(DecisionError::Terminal {
            reason: BrokerAcquisitionTerminalReason::ReplyOutcomeUnknown,
            ..
        })
    ));
}

#[test]
fn only_the_publisher_can_withhold_a_reserved_reply_and_only_once() {
    let state = AcquisitionState::default()
        .evolve(&accepted())
        .expect("accepted")
        .evolve(&dispatched())
        .expect("dispatched")
        .evolve(&succeeded())
        .expect("succeeded");
    let reserve = ReserveReply {
        stream_id: "acquisition".to_owned(),
        acquisition_ref: acquisition_ref(),
    };
    let (state, _) = evaluate_decision(state, &reserve).expect("reserve reply");
    let recovery = WithholdAwaitingReply::new(
        reserve.stream_id.clone(),
        reserve.acquisition_ref.clone(),
        ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_AUTHORITY_CHANGED,
    )
    .expect("valid command");
    assert!(matches!(
        evaluate_decision(state.clone(), &recovery),
        Err(DecisionError::Rejected(AcquisitionCommandError::WrongPhase))
    ));
    let publish = RecordReplyWithheld::new(
        reserve.stream_id,
        reserve.acquisition_ref,
        ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_AUTHORITY_CHANGED,
    )
    .expect("valid command");
    let (state, _) = evaluate_decision(state, &publish).expect("withhold");
    assert!(matches!(
        evaluate_decision(state, &publish),
        Err(DecisionError::Terminal {
            reason: BrokerAcquisitionTerminalReason::ReplyWithheld,
            ..
        })
    ));
}

#[test]
fn rejects_events_before_genesis_and_duplicate_genesis() {
    assert_eq!(
        AcquisitionState::default().evolve(&dispatched()),
        Err(AcquisitionEvolveError::MissingGenesis)
    );
    let state = AcquisitionState::default().evolve(&accepted()).expect("accepted");
    assert_eq!(
        state.evolve(&accepted()),
        Err(AcquisitionEvolveError::InvalidTransition)
    );
}

#[test]
fn rejects_publication_without_a_reservation() {
    let state = AcquisitionState::default()
        .evolve(&accepted())
        .expect("accepted")
        .evolve(&dispatched())
        .expect("dispatched")
        .evolve(&succeeded())
        .expect("succeeded");
    assert_eq!(
        state.evolve(&AcquisitionEvent::from_event(acquisition_event::Event::ReplyPublished(
            Box::new(AcquisitionReplyPublished {
                acquisition_ref: MessageField::some(acquisition_ref()),
            })
        ),)),
        Err(AcquisitionEvolveError::InvalidTransition)
    );
}

#[test]
fn rejects_success_for_a_different_operation() {
    let state = AcquisitionState::default()
        .evolve(&accepted())
        .expect("accepted")
        .evolve(&dispatched())
        .expect("dispatched");
    let mut wrong = succeeded();
    if let Some(acquisition_event::Event::Succeeded(event)) = wrong.0.event.as_mut() {
        event.credential_operation_id = MessageField::some(CredentialOperationId {
            value: "other".to_owned(),
        });
    }
    assert_eq!(state.evolve(&wrong), Err(AcquisitionEvolveError::ScopeMismatch));
}

#[test]
fn failure_before_dispatch_is_terminal() {
    let failure = AcquisitionFailure {
        reason: AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_DENIED.into(),
        retry_after: Default::default(),
    };
    let failed = AcquisitionEvent::from_event(acquisition_event::Event::Failed(Box::new(AcquisitionFailed {
        acquisition_ref: MessageField::some(acquisition_ref()),
        failure: MessageField::some(AcquisitionFailureRecord {
            origin: Some(acquisition_failure_record::Origin::BeforeDispatch(Box::new(failure))),
        }),
    })));
    let state = AcquisitionState::default()
        .evolve(&accepted())
        .expect("accepted")
        .evolve(&failed)
        .expect("failed");
    assert_eq!(
        trogon_decider_testing::terminal_reason(&state),
        Some(BrokerAcquisitionTerminalReason::Failed)
    );
    let status = state.status().expect("status");
    assert!(matches!(
        status.custody,
        Some(trogonai_credential_broker_proto::v1alpha1::acquisition_status::Custody::Failed(_))
    ));
    assert_eq!(
        state.evolve(&dispatched()),
        Err(AcquisitionEvolveError::InvalidTransition)
    );
}

#[test]
fn withheld_requires_a_successful_custody_outcome() {
    let state = AcquisitionState::default()
        .evolve(&accepted())
        .expect("accepted")
        .evolve(&dispatched())
        .expect("dispatched")
        .evolve(&succeeded())
        .expect("succeeded");
    let state = state
        .evolve(&AcquisitionEvent::from_event(acquisition_event::Event::ReplyWithheld(
            Box::new(AcquisitionReplyWithheld {
                acquisition_ref: MessageField::some(acquisition_ref()),
                reason: ReplyWithholdingReason::REPLY_WITHHOLDING_REASON_AUTHORITY_CHANGED.into(),
            }),
        )))
        .expect("withheld");
    assert_eq!(
        trogon_decider_testing::terminal_reason(&state),
        Some(BrokerAcquisitionTerminalReason::ReplyWithheld)
    );
    let status = state.status().expect("status");
    let Some(trogonai_credential_broker_proto::v1alpha1::acquisition_status::Custody::Succeeded(completed)) =
        status.custody
    else {
        panic!("expected success");
    };
    assert!(matches!(
        completed.reply.publication,
        Some(trogonai_credential_broker_proto::v1alpha1::acquisition_reply_status::Publication::Withheld(_))
    ));
}

#[test]
fn empty_acceptance_is_still_a_valid_genesis_shape() {
    let accepted = AcquisitionAccepted {
        acquisition_ref: MessageField::some(acquisition_ref()),
        acceptance: MessageField::some(AcquisitionAcceptance::default()),
    };
    let event = AcquisitionEvent::from_event(acquisition_event::Event::Accepted(Box::new(accepted)));
    assert_eq!(
        AcquisitionState::default().evolve(&event),
        Err(AcquisitionEvolveError::MissingField)
    );
}

#[test]
fn empty_marker_is_used_in_accepted_phase() {
    let state = AcquisitionState::default().evolve(&accepted()).expect("accepted");
    let AcquisitionState::Present(acquisition) = state else {
        panic!("present");
    };
    assert!(matches!(
        acquisition.phase.as_ref(),
        Some(Phase::Accepted(marker)) if **marker == Empty::default()
    ));
}
