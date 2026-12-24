use checkout_verification::{Command, Event, Payment, Refused};
use trogon_decider::{
    Decider, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, TestCase,
    WritePrecondition,
};

fn payment(command: Command) -> Payment {
    Payment {
        order: "order-1".to_owned(),
        command,
    }
}

#[test]
fn decisions_are_fenced_to_the_replayed_order() {
    let command = payment(Command::Request);
    assert_eq!(command.stream_id(), "order-1");
    assert_eq!(
        Payment::WRITE_PRECONDITION,
        WritePrecondition::StreamUnchanged
    );
    TestCase::new()
        .given_no_history()
        .when(command)
        .then([Event::Requested]);
}

#[test]
fn late_authorization_can_resolve_a_timeout_without_resending_the_request() {
    let history = [Event::Requested, Event::TimedOut];
    TestCase::new()
        .given(history)
        .when(payment(Command::Request))
        .then_error(Refused);
    TestCase::new()
        .given(history)
        .when(payment(Command::Capture))
        .then_error(Refused);
    TestCase::new()
        .given(history)
        .when(payment(Command::Authorize))
        .then([Event::Authorized]);
    TestCase::new()
        .given(history)
        .when(payment(Command::Decline))
        .then([Event::Declined]);
}

#[test]
fn capture_requires_authorization_and_cannot_repeat() {
    TestCase::new()
        .given([Event::Requested, Event::Declined])
        .when(payment(Command::Capture))
        .then_error(Refused);
    let authorized = [Event::Requested, Event::Authorized];
    TestCase::new()
        .given(authorized)
        .when(payment(Command::Authorize))
        .then_error(Refused);
    TestCase::new()
        .given(authorized)
        .when(payment(Command::Capture))
        .then([Event::Captured]);
    TestCase::new()
        .given([Event::Requested, Event::Authorized, Event::Captured])
        .when(payment(Command::Capture))
        .then_error(Refused);
}

#[test]
fn exactly_the_published_one_byte_tags_round_trip_in_v1() {
    const V1: &str = "checkout.payment.v1";
    let variants = [
        Event::Requested,
        Event::Authorized,
        Event::Declined,
        Event::TimedOut,
        Event::Captured,
    ];
    for tag in 0..=u8::MAX {
        let result = Event::decode(EventData::new(V1, &[tag]));
        if (1..=5).contains(&tag) {
            let event = variants[usize::from(tag - 1)];
            assert_eq!(event.event_type().unwrap(), V1);
            assert_eq!(event.encode().unwrap(), vec![tag]);
            assert_eq!(result.unwrap(), EventDecodeOutcome::Decoded(event));
        } else {
            assert!(result.is_err());
        }
        for extra in 0..=u8::MAX {
            assert!(Event::decode(EventData::new(V1, &[tag, extra])).is_err());
        }
    }
    assert!(Event::decode(EventData::new(V1, &[])).is_err());
    for ty in ["checkout.payment.v2", "checkout.payment", "", "other"] {
        assert!(Event::decode(EventData::new(ty, &[1])).is_err());
    }
}
