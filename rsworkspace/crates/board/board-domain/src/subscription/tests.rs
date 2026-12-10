use super::*;
use trogon_decider::testing::TestCase;

fn subscribed(position: u64) -> v1::SubscriptionEvent {
    v1::SubscriptionEvent {
        event: Some(SubscriptionEventCase::Subscribed(Box::new(v1::ThreadSubscribed {
            position,
        }))),
    }
}

fn unsubscribed() -> v1::SubscriptionEvent {
    v1::SubscriptionEvent {
        event: Some(SubscriptionEventCase::Unsubscribed(Box::default())),
    }
}

fn subscribe(position: u64) -> Subscribe {
    Subscribe {
        subscription: "s1".into(),
        position,
    }
}

fn unsubscribe() -> Unsubscribe {
    Unsubscribe {
        subscription: "s1".into(),
    }
}

#[test]
fn subscribe_records_the_notification_floor() {
    TestCase::<Subscribe>::new()
        .given_no_history()
        .when(subscribe(7))
        .then([subscribed(7)]);
}

#[test]
fn subscribing_twice_is_a_no_op() {
    TestCase::<Subscribe>::new()
        .given([subscribed(7)])
        .when(subscribe(9))
        .then_error(SubscriptionError::AlreadySubscribed);
}

#[test]
fn resubscribing_moves_the_floor() {
    TestCase::<Subscribe>::new()
        .given([subscribed(7), unsubscribed()])
        .when(subscribe(12))
        .then([subscribed(12)]);
}

#[test]
fn unsubscribe_stops_notifications() {
    TestCase::<Unsubscribe>::new()
        .given([subscribed(7)])
        .when(unsubscribe())
        .then([unsubscribed()]);
}

#[test]
fn unsubscribing_when_not_subscribed_is_a_no_op() {
    TestCase::<Unsubscribe>::new()
        .given_no_history()
        .when(unsubscribe())
        .then_error(SubscriptionError::NotSubscribed);
}

#[test]
fn snapshot_round_trips_the_subscription() {
    for state in [
        SubscriptionState::default(),
        SubscriptionState::default().evolve(&subscribed(7)).unwrap(),
        SubscriptionState::default()
            .evolve(&subscribed(7))
            .unwrap()
            .evolve(&unsubscribed())
            .unwrap(),
    ] {
        let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
        let decoded = <SubscriptionState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();
        assert_eq!(decoded, state);
    }
}
