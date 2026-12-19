use super::*;
use crate::source::enroute::test_support::{TEST_ENDPOINT_URL, test_key};

#[test]
fn enroute_config_clone_roundtrips() {
    let config = EnrouteConfig {
        endpoint: EnrouteEndpoint::new(TEST_ENDPOINT_URL).unwrap(),
        public_keys: vec![test_key()],
        subject_prefix: DottedNatsToken::new("enroute").unwrap(),
        stream_name: NatsToken::new("ENROUTE").unwrap(),
        stream_max_age: StreamMaxAge::from_secs(3600).unwrap(),
        nats_ack_timeout: NonZeroDuration::from_secs(10).unwrap(),
        timestamp_tolerance: NonZeroDuration::from_secs(300).unwrap(),
    };

    let clone = config.clone();
    assert_eq!(clone.endpoint.authority(), "example.com");
    assert_eq!(clone.public_keys.len(), 1);
    assert_eq!(clone.subject_prefix.as_str(), "enroute");
    assert_eq!(clone.stream_name.as_str(), "ENROUTE");
}
