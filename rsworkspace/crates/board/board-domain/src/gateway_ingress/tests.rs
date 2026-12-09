use trogon_decider::{Decider, Decision, Evolve};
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

fn events<C: Decider>(decision: Decision<C>) -> trogon_decider::Events<C::Event> {
    match decision {
        Decision::Events(events) => events,
        _ => panic!("expected events"),
    }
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
    let integration = integration();
    let location = slack_location();
    let bind = BindGatewayLocation::new(integration.clone(), location.clone(), "brd-one");

    let state = GatewayBindingState::default();
    let decision = BindGatewayLocation::decide(&state, &bind).unwrap();
    let decided = events(decision);
    assert!(matches!(
        &decided.first().event,
        Some(GatewayBindingEventCase::LocationBound(_))
    ));
    let mut state = state.evolve(decided.first()).unwrap();
    assert_eq!(state.binding().unwrap().unwrap().board_id(), "brd-one");
    assert!(matches!(
        BindGatewayLocation::decide(&state, &bind),
        Err(GatewayIngressError::AlreadyBound)
    ));

    let unbind = UnbindGatewayLocation::new(integration.clone(), location.clone(), "brd-one");
    let event = events(UnbindGatewayLocation::decide(&state, &unbind).unwrap())
        .into_vec()
        .remove(0);
    state = state.evolve(&event).unwrap();
    assert!(state.binding().unwrap().is_none());

    let rebound = BindGatewayLocation::new(integration, location, "brd-two");
    let event = events(BindGatewayLocation::decide(&state, &rebound).unwrap())
        .into_vec()
        .remove(0);
    state = state.evolve(&event).unwrap();
    assert_eq!(state.binding().unwrap().unwrap().board_id(), "brd-two");
}

#[test]
fn unbind_rejects_a_different_board() {
    let integration = integration();
    let location = slack_location();
    let bind = BindGatewayLocation::new(integration.clone(), location.clone(), "brd-one");
    let state = GatewayBindingState::default();
    let event = events(BindGatewayLocation::decide(&state, &bind).unwrap())
        .into_vec()
        .remove(0);
    let state = state.evolve(&event).unwrap();
    let unbind = UnbindGatewayLocation::new(integration, location, "brd-two");

    assert!(matches!(
        UnbindGatewayLocation::decide(&state, &unbind),
        Err(GatewayIngressError::WrongBoard)
    ));
}

#[test]
fn binding_decide_rejects_a_stream_id_for_another_location() {
    let integration = integration();
    let mut bind = BindGatewayLocation::new(integration.clone(), slack_location(), "brd-one");
    bind.stream_id = gateway_binding_stream_id(&integration, &github_location());

    assert!(matches!(
        BindGatewayLocation::decide(&GatewayBindingState::default(), &bind),
        Err(GatewayIngressError::StreamMismatch)
    ));
}

#[test]
fn poison_records_once_per_delivery() {
    let integration = integration();
    let record = RecordGatewayPoison::new(
        integration.clone(),
        "Ev01",
        "slack-support.event.message",
        "malformed payload",
        "abcd",
    );
    let state = GatewayIngressState::default();
    let event = events(RecordGatewayPoison::decide(&state, &record).unwrap())
        .into_vec()
        .remove(0);

    assert!(matches!(&event.event, Some(GatewayIngressEventCase::PoisonRecorded(_))));
    let state = state.evolve(&event).unwrap();
    assert!(state.is_recorded("Ev01"));
    assert!(matches!(
        RecordGatewayPoison::decide(&state, &record),
        Err(GatewayIngressError::AlreadyRecorded)
    ));
}
