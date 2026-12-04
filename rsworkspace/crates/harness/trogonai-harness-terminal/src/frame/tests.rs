use std::num::NonZeroU64;

use super::{
    FrameHeader, FrameReadError, HEADER_LEN, InvalidFrameHeaderError, InvalidFramePayloadError, UnreadableFrameError,
    UnsendableFrameError, decode_frame, encode_frame, project_result_for_capabilities, read_frame, write_frame,
};
use crate::attention::AttentionState;
use crate::authority::AllowedControls;
use crate::checkpoint::{ScreenRecovery, ScreenUnavailableReason};
use crate::cursor::RawCursor;
use crate::lifecycle::{Action, Lifecycle};
use crate::limits::MAX_HOST_FRAME_BYTES;
use crate::message::{CorrelationId, InvalidMessageEnvelopeError, MessageEnvelope, MessageKind, MessagePayload};
use crate::protocol::{
    CURRENT_PROTOCOL_REVISION, PREVIOUS_PROTOCOL_REVISION, ProtocolCapabilities, ProtocolHello, ProtocolRange,
};
use crate::request::{ActionRequest, ListFilters};
use crate::result::{
    ActionOutcome, ActionResult, InspectResult, OutputPosition, SessionFacts, StructuredError, StructuredErrorCode,
};
use crate::shell::{Backend, PersistenceLevel};
use crate::text::{AuthorityText, ShellPath};
use trogonai_harness_types::SessionId;

fn exchange(value: u64) -> CorrelationId {
    CorrelationId::new(NonZeroU64::new(value).expect("an exchange"))
}

fn header(kind: MessageKind, capabilities: ProtocolCapabilities, payload: &[u8]) -> FrameHeader {
    FrameHeader::of(
        MessageEnvelope::new(CURRENT_PROTOCOL_REVISION, kind, capabilities, payload)
            .expect("an envelope this build can take in"),
    )
}

fn greeting() -> MessagePayload {
    MessagePayload::Hello(
        ProtocolHello::new(
            ProtocolRange::LOCAL,
            ProtocolCapabilities::KNOWN,
            ProtocolCapabilities::TMUX_RECOVERY,
        )
        .expect("a greeting this build could keep"),
    )
}

fn listing() -> MessagePayload {
    MessagePayload::Request(Box::new(ActionRequest::List(ListFilters {
        task_id: None,
        workspace_root: None,
        lifecycle: None,
        backend: None,
        owner_authority: None,
    })))
}

fn session_read() -> MessagePayload {
    let output = OutputPosition::new(
        RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 0),
        None,
        None,
        ScreenRecovery::Unavailable(ScreenUnavailableReason::Missing),
    )
    .expect("a session that has written nothing");
    MessagePayload::Response(Box::new(ActionOutcome::Success(ActionResult::Inspect(Box::new(
        InspectResult {
            session: SessionFacts {
                session_id: SessionId::new("r-session").expect("a session name"),
                lifecycle: Lifecycle::Running,
                attention: AttentionState::idle(),
                backend: Backend::Native,
                persistence: PersistenceLevel::Durable,
                model_managed: true,
                timed_out: false,
                output,
                next_actions: AllowedControls::READ
                    .with(AllowedControls::SCREEN)
                    .with(AllowedControls::INSPECT)
                    .with(AllowedControls::LIST),
            },
            shell: ShellPath::new("/bin/sh").expect("a shell that lives somewhere"),
            cwd: AuthorityText::new("/tmp").expect("somewhere to run"),
            command: None,
        },
    )))))
}

#[test]
fn a_message_survives_the_bytes_it_is_sent_as() {
    for (payload, correlation_id) in [
        (greeting(), None),
        (listing(), Some(exchange(3))),
        (MessagePayload::Cancel, Some(exchange(4))),
        (session_read(), Some(exchange(5))),
    ] {
        let frame = encode_frame(
            CURRENT_PROTOCOL_REVISION,
            ProtocolCapabilities::TMUX_RECOVERY,
            correlation_id,
            &payload,
        )
        .expect("a message this build can send");
        let message = decode_frame(&frame).expect("and read back");
        assert_eq!(message.payload(), &payload);
        assert_eq!(message.envelope().kind().correlation_id(), correlation_id);
    }
}

#[test]
fn a_greeting_belongs_to_no_exchange_and_everything_else_does() {
    assert_eq!(
        encode_frame(
            CURRENT_PROTOCOL_REVISION,
            ProtocolCapabilities::KNOWN,
            Some(exchange(1)),
            &greeting(),
        ),
        Err(UnsendableFrameError::UnexpectedCorrelationId)
    );
    assert_eq!(
        encode_frame(CURRENT_PROTOCOL_REVISION, ProtocolCapabilities::KNOWN, None, &listing(),),
        Err(UnsendableFrameError::MissingCorrelationId)
    );
}

#[test]
fn an_inspect_survives_projection_to_a_peer_one_revision_back() {
    let payload = session_read();
    let current = encode_frame(
        CURRENT_PROTOCOL_REVISION,
        ProtocolCapabilities::KNOWN,
        Some(exchange(1)),
        &payload,
    )
    .expect("a session read this build can send");
    assert_eq!(decode_frame(&current).expect("and read back").payload(), &payload);

    let older = encode_frame(
        PREVIOUS_PROTOCOL_REVISION,
        ProtocolCapabilities::KNOWN,
        Some(exchange(1)),
        &payload,
    )
    .expect("a session read a peer one revision back can be sent");
    assert_eq!(decode_frame(&older).expect("and read back").payload(), &payload);
}

#[test]
fn a_path_outside_the_workspace_is_named_only_to_a_peer_that_knows_the_name() {
    let refused = ActionOutcome::Failure(StructuredError {
        action: Action::Read,
        code: StructuredErrorCode::PathOutsideWorkspace,
        session_id: None,
        retryable: false,
    });
    assert_eq!(
        project_result_for_capabilities(refused.clone(), ProtocolCapabilities::PATH_OUTSIDE_WORKSPACE_ERROR,),
        refused
    );
    assert_eq!(
        project_result_for_capabilities(refused, ProtocolCapabilities::TMUX_RECOVERY),
        ActionOutcome::Failure(StructuredError {
            action: Action::Read,
            code: StructuredErrorCode::InvalidRequest,
            session_id: None,
            retryable: false,
        })
    );
}

#[test]
fn fewer_bytes_than_the_header_announced_is_a_frame_that_has_not_all_arrived() {
    let frame = encode_frame(
        CURRENT_PROTOCOL_REVISION,
        ProtocolCapabilities::KNOWN,
        Some(exchange(1)),
        &listing(),
    )
    .expect("a request this build can send");
    assert_eq!(
        decode_frame(&frame[..frame.len() - 1]),
        Err(UnreadableFrameError::TruncatedFrame)
    );
    let mut longer = frame.clone();
    longer.push(b' ');
    assert_eq!(
        decode_frame(&longer),
        Err(UnreadableFrameError::Payload(
            InvalidFramePayloadError::InvalidHostFrame
        ))
    );
    assert!(matches!(
        decode_frame(&frame[..HEADER_LEN - 1]),
        Err(UnreadableFrameError::Header(InvalidFrameHeaderError::TruncatedFrame))
    ));
}

#[test]
fn a_frame_written_to_a_writer_is_the_frame_read_off_a_reader() {
    let payload = listing();
    let frame = encode_frame(
        CURRENT_PROTOCOL_REVISION,
        ProtocolCapabilities::KNOWN,
        Some(exchange(9)),
        &payload,
    )
    .expect("a request this build can send");
    let mut written = Vec::new();
    write_frame(&mut written, &frame).expect("a writer that takes it");
    assert_eq!(written, frame);

    let mut reader = written.as_slice();
    let message = read_frame(&mut reader).expect("and a reader that gives it back");
    assert_eq!(message.payload(), &payload);

    let mut short = &written[..written.len() - 1];
    assert!(matches!(
        read_frame(&mut short),
        Err(FrameReadError::Unreadable(UnreadableFrameError::TruncatedFrame))
    ));
}

#[test]
fn a_header_is_the_bytes_the_contract_lays_out() {
    let rendered = header(
        MessageKind::Response {
            correlation_id: exchange(7),
            action: Action::Inspect,
        },
        ProtocolCapabilities::TMUX_RECOVERY,
        &[0; 9],
    )
    .render();

    assert_eq!(
        rendered,
        [
            b'T', b'G', b'T', b'H', // the protocol
            5, 0, // revision, little endian
            2, // a response
            5, // about an inspection
            4, 0, 0, 0, 0, 0, 0, 0, // tmux recovery is the third bit
            7, 0, 0, 0, 0, 0, 0, 0, // exchange seven
            9, 0, 0, 0, // nine bytes of payload
        ],
    );
}

#[test]
fn every_kind_of_message_survives_the_wire() {
    for kind in [
        MessageKind::Hello,
        MessageKind::Request {
            correlation_id: exchange(1),
            action: Action::Start,
        },
        MessageKind::Response {
            correlation_id: exchange(u64::MAX),
            action: Action::Close,
        },
        MessageKind::Cancel {
            correlation_id: exchange(2),
        },
    ] {
        let sent = header(kind, ProtocolCapabilities::KNOWN, &[0; 3]);

        assert_eq!(FrameHeader::decode(&sent.render()), Ok(sent));
    }
}

#[test]
fn a_frame_carries_nothing_before_its_header_is_whole() {
    let whole = header(MessageKind::Hello, ProtocolCapabilities::default(), &[]).render();

    assert_eq!(
        FrameHeader::decode(&whole[..HEADER_LEN - 1]),
        Err(InvalidFrameHeaderError::TruncatedFrame),
    );
}

#[test]
fn bytes_that_name_another_protocol_are_not_a_frame() {
    let mut bytes = header(MessageKind::Hello, ProtocolCapabilities::default(), &[]).render();
    bytes[3] = b'X';

    assert_eq!(
        FrameHeader::decode(&bytes),
        Err(InvalidFrameHeaderError::InvalidFrameMagic),
    );
}

#[test]
fn the_kind_byte_names_one_of_four_things() {
    let mut bytes = header(MessageKind::Hello, ProtocolCapabilities::default(), &[]).render();
    for kind in [3, 5, 255] {
        bytes[6] = kind;

        assert_eq!(
            FrameHeader::decode(&bytes),
            Err(InvalidFrameHeaderError::InvalidFrameKind),
        );
    }
}

#[test]
fn a_subject_is_an_action_of_the_kind_that_announced_it() {
    let mut bytes = header(
        MessageKind::Request {
            correlation_id: exchange(1),
            action: Action::Close,
        },
        ProtocolCapabilities::default(),
        &[],
    )
    .render();
    bytes[7] = 11;

    assert_eq!(
        FrameHeader::decode(&bytes),
        Err(InvalidFrameHeaderError::InvalidFrameSubject),
    );
}

#[test]
fn a_greeting_and_a_cancellation_are_about_nothing_in_particular() {
    for kind in [
        MessageKind::Hello,
        MessageKind::Cancel {
            correlation_id: exchange(1),
        },
    ] {
        let mut bytes = header(kind, ProtocolCapabilities::default(), &[]).render();
        bytes[7] = 1;

        assert_eq!(
            FrameHeader::decode(&bytes),
            Err(InvalidFrameHeaderError::InvalidFrameSubject),
        );
    }
}

#[test]
fn a_greeting_precedes_every_exchange_so_it_belongs_to_none() {
    let mut bytes = header(MessageKind::Hello, ProtocolCapabilities::default(), &[]).render();
    bytes[16] = 1;

    assert_eq!(
        FrameHeader::decode(&bytes),
        Err(InvalidFrameHeaderError::UnexpectedCorrelationId),
    );
}

#[test]
fn everything_that_is_not_a_greeting_belongs_to_one() {
    for kind in [
        MessageKind::Request {
            correlation_id: exchange(1),
            action: Action::Read,
        },
        MessageKind::Response {
            correlation_id: exchange(1),
            action: Action::Read,
        },
        MessageKind::Cancel {
            correlation_id: exchange(1),
        },
    ] {
        let mut bytes = header(kind, ProtocolCapabilities::default(), &[]).render();
        bytes[16] = 0;

        assert_eq!(
            FrameHeader::decode(&bytes),
            Err(InvalidFrameHeaderError::MissingCorrelationId),
        );
    }
}

#[test]
fn a_revision_this_build_does_not_read_is_refused_before_the_payload() {
    let mut bytes = header(MessageKind::Hello, ProtocolCapabilities::default(), &[]).render();
    bytes[4] = CURRENT_PROTOCOL_REVISION as u8 + 1;

    assert_eq!(
        FrameHeader::decode(&bytes),
        Err(InvalidMessageEnvelopeError::UnsupportedProtocolRevision(CURRENT_PROTOCOL_REVISION + 1).into()),
    );
}

#[test]
fn a_capability_nobody_here_knows_is_refused_before_the_payload() {
    let mut bytes = header(MessageKind::Hello, ProtocolCapabilities::default(), &[]).render();
    bytes[15] = 0x80;

    assert_eq!(
        FrameHeader::decode(&bytes),
        Err(InvalidMessageEnvelopeError::UnknownRequiredCapability.into()),
    );
}

#[test]
fn a_payload_longer_than_a_frame_is_refused_before_it_arrives() {
    let mut bytes = header(MessageKind::Hello, ProtocolCapabilities::default(), &[]).render();
    let too_long = u32::try_from(MAX_HOST_FRAME_BYTES).expect("a frame bound") + 1;
    bytes[24..28].copy_from_slice(&too_long.to_le_bytes());

    assert_eq!(
        FrameHeader::decode(&bytes),
        Err(InvalidMessageEnvelopeError::HostFrameTooLarge.into()),
    );
}

#[test]
fn an_envelope_describes_the_payload_that_actually_arrived() {
    let announced = header(MessageKind::Hello, ProtocolCapabilities::default(), &[0; 4]);

    assert_eq!(
        announced
            .envelope(&[0; 4])
            .expect("the payload the header announced")
            .payload_len(),
        4,
    );
    assert_eq!(
        announced.envelope(&[0; 5]),
        Err(InvalidFramePayloadError::InvalidHostFrame),
    );
}
