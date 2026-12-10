use trogon_decider::testing::TestCase;
use trogonai_proto::board::gateway_ingress::{GatewayBindingEventCase, GatewayIngressEventCase};

use super::*;

fn integration() -> GatewayIntegration {
    GatewayIntegration::new("slack", "support").unwrap()
}

fn slack_location() -> ProviderLocation {
    ProviderLocation::slack_channel("T01", "C01").unwrap()
}

fn github_location() -> ProviderLocation {
    ProviderLocation::github_repository(42).unwrap()
}

fn bound(location: &ProviderLocation, board_id: &str) -> GatewayBindingEvent {
    GatewayBindingEvent {
        event: Some(GatewayBindingEventCase::LocationBound(Box::new(
            v1::GatewayLocationBound {
                integration: v1::ProviderIntegration::from(&integration()).into(),
                location: v1::ProviderLocation::from(location).into(),
                board_id: board_id.to_owned(),
            },
        ))),
    }
}

fn unbound(location: &ProviderLocation, board_id: &str) -> GatewayBindingEvent {
    GatewayBindingEvent {
        event: Some(GatewayBindingEventCase::LocationUnbound(Box::new(
            v1::GatewayLocationUnbound {
                integration: v1::ProviderIntegration::from(&integration()).into(),
                location: v1::ProviderLocation::from(location).into(),
                board_id: board_id.to_owned(),
            },
        ))),
    }
}

fn poisoned(delivery_id: &str) -> GatewayIngressEvent {
    GatewayIngressEvent {
        event: Some(GatewayIngressEventCase::PoisonRecorded(Box::new(
            v1::GatewayPoisonRecorded {
                integration: v1::ProviderIntegration::from(&integration()).into(),
                delivery_id: delivery_id.to_owned(),
                subject: "slack-support.event.message".to_owned(),
                reason: "malformed payload".to_owned(),
                payload_sha256: "abcd".to_owned(),
            },
        ))),
    }
}

fn record_poison(delivery_id: &str) -> RecordGatewayPoison {
    RecordGatewayPoison::new(
        integration(),
        delivery_id,
        "slack-support.event.message",
        "malformed payload",
        "abcd",
    )
}

#[test]
fn integration_and_location_validate_provider_values() {
    assert!(GatewayIntegration::new("slack", "support").is_ok());
    assert!(GatewayIntegration::new("slack", "bad.id").is_err());
    assert!(GatewayIntegration::new("", "support").is_err());
    assert!(ProviderLocation::slack_channel("T01", "C01").is_ok());
    assert!(ProviderLocation::slack_channel("", "C01").is_err());
    assert!(ProviderLocation::github_repository(42).is_ok());
    assert!(ProviderLocation::github_repository(0).is_err());
}

#[test]
fn stream_ids_are_stable_and_separate_integrations_and_locations() {
    let integration = integration();
    let other_integration = GatewayIntegration::new("github", "support").unwrap();
    let first = gateway_binding_stream_id(&integration, &slack_location());

    assert_eq!(first, gateway_binding_stream_id(&integration, &slack_location()));
    assert!(valid_binding_stream_id(&first));
    assert_ne!(first, gateway_binding_stream_id(&integration, &github_location()));
    assert_ne!(first, gateway_binding_stream_id(&other_integration, &slack_location()));
    assert_ne!(first, gateway_poison_stream_id(&integration));
}

#[test]
fn binding_decide_binds_once_unbinds_and_rebinds() {
    let location = slack_location();
    let bind = || BindGatewayLocation::new(integration(), location.clone(), "brd-one");

    let first = TestCase::new()
        .given_no_history()
        .when(bind())
        .then([bound(&location, "brd-one")]);
    assert_eq!(
        first.resulting_state().binding().unwrap().unwrap().board_id(),
        "brd-one"
    );

    TestCase::new()
        .given([bound(&location, "brd-one")])
        .when(bind())
        .then_error(GatewayIngressError::AlreadyBound);

    let released = TestCase::new()
        .given([bound(&location, "brd-one")])
        .when(UnbindGatewayLocation::new(integration(), location.clone(), "brd-one"))
        .then([unbound(&location, "brd-one")]);
    assert!(released.resulting_state().binding().unwrap().is_none());

    let rebound = TestCase::new()
        .given([bound(&location, "brd-one"), unbound(&location, "brd-one")])
        .when(BindGatewayLocation::new(integration(), location.clone(), "brd-two"))
        .then([bound(&location, "brd-two")]);
    assert_eq!(
        rebound.resulting_state().binding().unwrap().unwrap().board_id(),
        "brd-two"
    );
}

#[test]
fn unbind_rejects_a_different_board() {
    let location = slack_location();

    TestCase::new()
        .given([bound(&location, "brd-one")])
        .when(UnbindGatewayLocation::new(integration(), location, "brd-two"))
        .then_error(GatewayIngressError::WrongBoard);
}

#[test]
fn binding_decide_rejects_a_stream_id_for_another_location() {
    let integration = integration();
    let mut bind = BindGatewayLocation::new(integration.clone(), slack_location(), "brd-one");
    bind.stream_id = gateway_binding_stream_id(&integration, &github_location());

    TestCase::new()
        .given_no_history()
        .when(bind)
        .then_error(GatewayIngressError::StreamMismatch);
}

#[test]
fn poison_records_once_per_delivery() {
    let recorded = TestCase::new()
        .given_no_history()
        .when(record_poison("Ev01"))
        .then([poisoned("Ev01")]);
    assert!(recorded.resulting_state().is_recorded("Ev01"));

    TestCase::new()
        .given([poisoned("Ev01")])
        .when(record_poison("Ev01"))
        .then_error(GatewayIngressError::AlreadyRecorded);
}
