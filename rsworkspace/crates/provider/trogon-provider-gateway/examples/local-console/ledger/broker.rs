//! Keep a row even when a broker record cannot be decoded. Only codec-owned
//! labels, enumerated outcomes and hashed correlation IDs leave this module.
use async_nats::jetstream::message::StreamMessage;
use trogon_decider::EventData;
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_secrets_service::{
    broker::{
        codec::{AcquisitionEvent, CustodyOperationEventEnvelope},
        executor_authority::history::ExecutorRegistrationEvent,
        store::{ACQUISITION_STREAM, CUSTODY_STREAM},
    },
    broker_credential_history::{CREDENTIAL_HISTORY_STREAM, CredentialHistoryEvent},
};
use trogonai_proto::{
    connections::types::v1alpha1::EffectOutcome,
    secrets::{
        broker::{
            custody::v1alpha1::custody_operation_event::Event as Custody,
            v1alpha1::{
                AcquisitionPurpose, AcquisitionRef, acquisition_event::Event as Acquisition, acquisition_purpose,
            },
        },
        credentials::v1alpha1::credential_event::Event as Credential,
    },
};

use super::{Detail, correlation, decode, operation, reference};

pub(super) fn describe(stream: &str, message: &StreamMessage) -> Detail {
    let mut types = message.headers.get_all(TROGON_EVENT_TYPE);
    let detail = match (types.next(), types.next()) {
        (Some(name), None) => project(stream, EventData::new(name.as_str(), &message.payload)),
        _ => None,
    };
    detail.unwrap_or(Detail {
        event: "UnknownEvent",
        outcome: Some("unknown"),
        ..Default::default()
    })
}

fn project(stream: &str, data: EventData<'_>) -> Option<Detail> {
    match stream {
        "BROKER_TEST_EXECUTORS" => {
            let (_, event) = decode::<ExecutorRegistrationEvent>(data)?;
            Some(Detail {
                event,
                ..Default::default()
            })
        }
        CREDENTIAL_HISTORY_STREAM => credential(data),
        ACQUISITION_STREAM => acquisition(data),
        CUSTODY_STREAM => custody(data),
        _ => None,
    }
}

fn credential(data: EventData<'_>) -> Option<Detail> {
    let (record, event) = decode::<CredentialHistoryEvent>(data)?;
    let (outcome, id) = match record.0.event.as_ref()? {
        Credential::Established(_)
        | Credential::MaterialRotated(_)
        | Credential::Invalidated(_)
        | Credential::Resealed(_)
        | Credential::Revoked(_)
        | Credential::MaterialDestroyed(_)
        | Credential::CleanupDebtRecorded(_) => (None, None),
        Credential::BundleStaged(e) => (None, reference(&e.attempt_ref.attempt_id.value)),
        Credential::StagePromotionProtected(e) => (None, reference(&e.binding.attempt_ref.attempt_id.value)),
        Credential::StagePromoted(e) => (
            None,
            reference(&e.promotion_protection.binding.attempt_ref.attempt_id.value),
        ),
        Credential::StageDiscarded(e) => (None, reference(&e.discard_evidence.attempt_ref.attempt_id.value)),
        Credential::TokenSetPromoted(e) => (None, reference(&e.attempt_ref.attempt_id.value)),
        Credential::RefreshDispatched(e) => (None, reference(&e.operation_id.value)),
        Credential::RefreshCommitted(e) => (Some("succeeded"), reference(&e.operation_id.value)),
        Credential::RefreshRejected(e) => (Some("rejected"), reference(&e.operation_id.value)),
        Credential::RefreshOutcomeUnknown(e) => (Some("unknown"), reference(&e.operation_id.value)),
        Credential::ProviderRevokeSettled(e) => {
            let outcome = match e.outcome.as_known() {
                Some(EffectOutcome::Confirmed) => "confirmed",
                Some(EffectOutcome::Unsupported) => "unsupported",
                Some(EffectOutcome::Rejected) => "rejected",
                Some(EffectOutcome::Unavailable) => "unavailable",
                _ => "unknown",
            };
            (Some(outcome), None)
        }
    };
    Some(Detail {
        event,
        outcome,
        correlation: id,
        ..Default::default()
    })
}

// Acceptance links the invocation to the acquisition. Only the latter is
// present throughout dispatch, custody, settlement and reply publication.
fn acquisition_link(reference: &AcquisitionRef) -> Option<String> {
    let digest = &reference.acquisition_id.sha256;
    (digest.len() == 32).then(|| correlation(&hex::encode(digest)))
}

fn replacement(purpose: &AcquisitionPurpose) -> Option<&'static str> {
    matches!(purpose.purpose, Some(acquisition_purpose::Purpose::Replacement(_))).then_some("replacement")
}

fn acquisition(data: EventData<'_>) -> Option<Detail> {
    let (record, event) = decode::<AcquisitionEvent>(data)?;
    let mut detail = Detail {
        event,
        ..Default::default()
    };
    let (request, outcome) = match record.0.event.as_ref()? {
        Acquisition::Accepted(e) => {
            let grant = &e.acceptance.granted_use.grant_ref.grant_id.value;
            detail.operation = operation(grant);
            detail.correlation = reference(&e.acceptance.invocation_id.value).or_else(|| reference(grant));
            (&e.acquisition_ref, replacement(&e.acceptance.purpose))
        }
        Acquisition::ModelAccepted(e) => {
            let grant = &e.acceptance.workload_use.grant_ref.grant_id.value;
            detail.operation = operation(grant);
            detail.correlation = reference(&e.acceptance.invocation_id.value).or_else(|| reference(grant));
            (&e.acquisition_ref, replacement(&e.acceptance.purpose))
        }
        Acquisition::Dispatched(e) => (&e.acquisition_ref, None),
        Acquisition::OutcomeUnknown(e) => (&e.acquisition_ref, Some("unknown")),
        Acquisition::Succeeded(e) => (&e.acquisition_ref, Some("succeeded")),
        Acquisition::Failed(e) => (&e.acquisition_ref, Some("failed")),
        Acquisition::ReplyReserved(e) => (&e.acquisition_ref, None),
        Acquisition::ReplyPublished(e) => (&e.acquisition_ref, Some("published")),
        Acquisition::ReplyWithheld(e) => (&e.acquisition_ref, Some("withheld")),
        Acquisition::ReplyOutcomeUnknown(e) => (&e.acquisition_ref, Some("unknown")),
    };
    detail.acquisition = acquisition_link(request);
    detail.outcome = outcome;
    Some(detail)
}

fn custody(data: EventData<'_>) -> Option<Detail> {
    let (envelope, _) = decode::<CustodyOperationEventEnvelope>(data)?;
    let (event, outcome, refresh) = match envelope.0.event.as_ref()? {
        Custody::Claimed(_) => ("CustodyOperationClaimed", None, None),
        Custody::RefreshLinked(e) => ("CustodyRefreshLinked", None, reference(&e.refresh_operation_id.value)),
        Custody::ConsumptiveExchangeReserved(_) => ("CustodyConsumptiveExchangeReserved", None, None),
        Custody::OutcomeUnknown(_) => ("CustodyOutcomeUnknown", Some("unknown"), None),
        Custody::Succeeded(_) => ("CustodySucceeded", Some("succeeded"), None),
        Custody::Failed(_) => ("CustodyFailed", Some("failed"), None),
    };
    Some(Detail {
        event,
        outcome,
        correlation: refresh,
        acquisition: acquisition_link(&envelope.0.operation.acquisition_ref),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use buffa::{Message, MessageField, MessageName};
    use trogonai_proto::{
        connections::types::v1alpha1::{CredentialOperationId, InvocationId},
        secrets::{
            broker::{
                custody::v1alpha1::{CredentialRefreshRef, CustodyOperationEvent, CustodyOperationRef},
                v1alpha1::{AcquisitionEvidence, AcquisitionId, AcquisitionReplyPublished, ModelAcquisitionAccepted},
            },
            credentials::v1alpha1::CredentialRefreshOutcomeUnknown,
        },
    };

    fn message<T: Message + MessageName>(event: T) -> StreamMessage {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(TROGON_EVENT_TYPE, T::FULL_NAME);
        StreamMessage {
            subject: "private.subject".into(),
            sequence: 1,
            headers,
            payload: event.encode_to_vec().into(),
            time: async_nats::datetime::now(),
        }
    }

    fn request() -> AcquisitionRef {
        AcquisitionRef {
            acquisition_id: MessageField::some(AcquisitionId { sha256: vec![7; 32] }),
            ..Default::default()
        }
    }

    #[test]
    fn broker_links_invocation_acquisition_and_refresh_without_returning_raw_ids() {
        let mut evidence = AcquisitionEvidence {
            invocation_id: MessageField::some(InvocationId {
                value: "invocation".into(),
            }),
            ..Default::default()
        };
        evidence
            .workload_use
            .get_or_insert_default()
            .grant_ref
            .get_or_insert_default()
            .grant_id
            .get_or_insert_default()
            .value = "models".into();
        let accepted = describe(
            ACQUISITION_STREAM,
            &message(ModelAcquisitionAccepted {
                acquisition_ref: MessageField::some(request()),
                acceptance: MessageField::some(evidence),
            }),
        );
        let reply = describe(
            ACQUISITION_STREAM,
            &message(AcquisitionReplyPublished {
                acquisition_ref: MessageField::some(request()),
            }),
        );
        let refresh = CredentialOperationId {
            value: "refresh".into(),
        };
        let linked = describe(
            CUSTODY_STREAM,
            &message(CustodyOperationEvent {
                operation: MessageField::some(CustodyOperationRef {
                    acquisition_ref: MessageField::some(request()),
                    ..Default::default()
                }),
                event: Some(Custody::RefreshLinked(Box::new(CredentialRefreshRef {
                    refresh_operation_id: MessageField::some(refresh.clone()),
                    ..Default::default()
                }))),
            }),
        );
        let unknown = describe(
            CREDENTIAL_HISTORY_STREAM,
            &message(CredentialRefreshOutcomeUnknown {
                operation_id: MessageField::some(refresh),
                ..Default::default()
            }),
        );
        assert_eq!(accepted.event, "ModelAcquisitionAccepted");
        assert_eq!(accepted.operation, Some("models"));
        assert_eq!(accepted.correlation, Some(correlation("invocation")));
        assert_eq!(accepted.acquisition, Some(correlation(&hex::encode([7; 32]))));
        assert_eq!(reply.event, "AcquisitionReplyPublished");
        assert_eq!(reply.outcome, Some("published"));
        assert_eq!(reply.acquisition, accepted.acquisition);
        assert_eq!(linked.event, "CustodyRefreshLinked");
        assert_eq!(linked.acquisition, accepted.acquisition);
        assert_eq!(linked.correlation, Some(correlation("refresh")));
        assert_eq!(unknown.event, "CredentialRefreshOutcomeUnknown");
        assert_eq!(unknown.outcome, Some("unknown"));
        assert_eq!(unknown.correlation, linked.correlation);
    }

    #[test]
    fn workload_recovery_reports_the_replacement_purpose_without_exposing_evidence() {
        let mut evidence = AcquisitionEvidence::default();
        evidence
            .workload_use
            .get_or_insert_default()
            .grant_ref
            .get_or_insert_default()
            .grant_id
            .get_or_insert_default()
            .value = "models".into();
        let row = |evidence| {
            describe(
                ACQUISITION_STREAM,
                &message(ModelAcquisitionAccepted {
                    acquisition_ref: MessageField::some(request()),
                    acceptance: MessageField::some(evidence),
                }),
            )
        };
        evidence.purpose.get_or_insert_default().purpose = Some(acquisition_purpose::Purpose::Initial(Box::default()));
        assert_eq!(row(evidence.clone()).outcome, None);
        evidence.purpose.get_or_insert_default().purpose =
            Some(acquisition_purpose::Purpose::Replacement(Box::default()));
        let replacement = row(evidence);
        assert_eq!(replacement.event, "ModelAcquisitionAccepted");
        assert_eq!(replacement.operation, Some("models"));
        assert_eq!(replacement.outcome, Some("replacement"));
    }

    #[test]
    fn unknown_malformed_and_ambiguous_records_keep_one_safe_row() {
        let mut row = message(AcquisitionReplyPublished {
            acquisition_ref: MessageField::some(request()),
        });
        let check = |stream: &str, message: &StreamMessage| {
            let detail = describe(stream, message);
            assert_eq!(detail.event, "UnknownEvent");
            assert_eq!(detail.correlation, None);
            assert_eq!(detail.acquisition, None);
            assert_eq!(detail.operation, None);
            assert_eq!(detail.outcome, Some("unknown"));
            assert_eq!(detail.http_status, None);
        };
        check(CREDENTIAL_HISTORY_STREAM, &row);
        row.headers.append(TROGON_EVENT_TYPE, "untrusted.header");
        check(ACQUISITION_STREAM, &row);
        row.headers
            .insert(TROGON_EVENT_TYPE, AcquisitionReplyPublished::FULL_NAME);
        row.payload = vec![0xff].into();
        check(ACQUISITION_STREAM, &row);
        row.headers = async_nats::HeaderMap::new();
        check(CUSTODY_STREAM, &row);
        row.headers.insert(TROGON_EVENT_TYPE, "untrusted.header");
        check("BROKER_TEST_EXECUTORS", &row);
    }
}
