use super::*;

#[test]
fn an_id_is_the_outbound_number_under_the_trogonai_prefix() {
    assert_eq!("trogonai-7", AcpUrlElicitationId::of_outbound(7).as_str());
}

#[test]
fn two_outbound_requests_are_never_given_the_same_id() {
    assert_ne!(AcpUrlElicitationId::of_outbound(1), AcpUrlElicitationId::of_outbound(2));
}

#[test]
fn the_id_displays_as_what_the_wire_carries() {
    let id = AcpUrlElicitationId::of_outbound(42);

    assert_eq!(id.as_str(), id.to_string());
}
