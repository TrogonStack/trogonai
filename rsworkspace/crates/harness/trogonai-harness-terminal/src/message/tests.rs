use super::*;
use crate::protocol::ProtocolRange;
use crate::result::{StructuredError, StructuredErrorCode};

fn exchange() -> CorrelationId {
    CorrelationId::new(NonZeroU64::new(7).expect("an exchange past zero"))
}

fn greeting() -> ProtocolHello {
    ProtocolHello::new(
        ProtocolRange::LOCAL,
        ProtocolCapabilities::KNOWN,
        ProtocolCapabilities::default(),
    )
    .expect("a greeting requiring nothing")
}

fn refusal(action: Action) -> MessagePayload {
    MessagePayload::Response(Box::new(ActionOutcome::Failure(StructuredError {
        action,
        code: StructuredErrorCode::Cancelled,
        session_id: None,
        retryable: false,
    })))
}

#[test]
fn a_greeting_reaches_further_back_than_anything_else() {
    assert_eq!(MessageKind::Hello.oldest_revision(), OLDEST_HELLO_REVISION);
    assert_eq!(
        MessageKind::Cancel {
            correlation_id: exchange()
        }
        .oldest_revision(),
        PREVIOUS_PROTOCOL_REVISION
    );
}

#[test]
fn a_frame_written_in_a_revision_this_build_does_not_read_is_refused() {
    assert_eq!(
        MessageEnvelope::new(
            OLDEST_HELLO_REVISION,
            MessageKind::Cancel {
                correlation_id: exchange()
            },
            ProtocolCapabilities::default(),
            &[],
        ),
        Err(InvalidMessageEnvelopeError::UnsupportedProtocolRevision(
            OLDEST_HELLO_REVISION
        )),
    );
    assert!(
        MessageEnvelope::new(
            OLDEST_HELLO_REVISION,
            MessageKind::Hello,
            ProtocolCapabilities::default(),
            &[],
        )
        .is_ok()
    );
    assert_eq!(
        MessageEnvelope::new(
            CURRENT_PROTOCOL_REVISION + 1,
            MessageKind::Hello,
            ProtocolCapabilities::default(),
            &[],
        ),
        Err(InvalidMessageEnvelopeError::UnsupportedProtocolRevision(
            CURRENT_PROTOCOL_REVISION + 1
        )),
    );
}

#[test]
fn a_frame_cannot_require_a_capability_nobody_here_knows() {
    assert_eq!(
        MessageEnvelope::new(
            CURRENT_PROTOCOL_REVISION,
            MessageKind::Hello,
            ProtocolCapabilities::from_bits(1 << 40),
            &[],
        ),
        Err(InvalidMessageEnvelopeError::UnknownRequiredCapability),
    );
}

#[test]
fn a_frame_carries_no_more_than_a_frame_carries() {
    assert_eq!(
        MessageEnvelope::new(
            CURRENT_PROTOCOL_REVISION,
            MessageKind::Hello,
            ProtocolCapabilities::default(),
            &vec![0; MAX_HOST_FRAME_BYTES + 1],
        ),
        Err(InvalidMessageEnvelopeError::HostFrameTooLarge),
    );
}

#[test]
fn an_envelope_describes_the_frame_it_was_built_from() {
    let envelope = MessageEnvelope::new(
        CURRENT_PROTOCOL_REVISION,
        MessageKind::Hello,
        ProtocolCapabilities::default(),
        b"hello",
    )
    .expect("a greeting this build reads");
    assert_eq!(envelope.payload_len(), 5);
    assert_eq!(envelope.revision(), CURRENT_PROTOCOL_REVISION);
    assert_eq!(envelope.kind(), MessageKind::Hello);
    assert_eq!(envelope.required_capabilities(), ProtocolCapabilities::default());
}

#[test]
fn a_message_carries_what_its_envelope_says_it_carries() {
    let envelope = MessageEnvelope::new(
        CURRENT_PROTOCOL_REVISION,
        MessageKind::Hello,
        ProtocolCapabilities::default(),
        &[],
    )
    .expect("a greeting this build reads");
    assert_eq!(
        HostMessage::new(envelope, MessagePayload::Cancel),
        Err(MessageKindMismatchError),
    );
    let message =
        HostMessage::new(envelope, MessagePayload::Hello(greeting())).expect("a greeting carrying a greeting");
    assert_eq!(message.envelope(), envelope);
    assert_eq!(message.payload().action(), None);
}

#[test]
fn an_answer_answers_the_action_its_envelope_names() {
    let envelope = MessageEnvelope::new(
        CURRENT_PROTOCOL_REVISION,
        MessageKind::Response {
            correlation_id: exchange(),
            action: Action::Read,
        },
        ProtocolCapabilities::default(),
        &[],
    )
    .expect("an answer this build reads");
    assert_eq!(
        HostMessage::new(envelope, refusal(Action::Close)),
        Err(MessageKindMismatchError),
    );
    assert!(HostMessage::new(envelope, refusal(Action::Read)).is_ok());
    assert_eq!(envelope.kind().correlation_id(), Some(exchange()));
    assert_eq!(exchange().value(), 7);
    assert_eq!(HostEvent::ScreenRecovery.label(), "screen_recovery");
}
