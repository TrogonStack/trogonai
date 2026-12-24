use super::*;
use trogon_nats::Location;

#[test]
fn requires_nats_tls_and_an_authenticated_workload() {
    let anonymous = NatsConfig::from_url("nats://nats.example");
    assert!(matches!(
        validate_nats_security(&anonymous),
        Err(OperatorError::NatsSecurity)
    ));

    let authenticated = NatsConfig::new(
        vec!["nats://nats.example".to_owned()],
        NatsAuth::Credentials(Location::parse("/example/workload.creds").unwrap()),
    );
    assert!(validate_nats_security(&authenticated).is_ok());
    assert!(matches!(
        validate_nats_security(&authenticated.with_tls(NatsTls::Disabled)),
        Err(OperatorError::NatsSecurity)
    ));
}
