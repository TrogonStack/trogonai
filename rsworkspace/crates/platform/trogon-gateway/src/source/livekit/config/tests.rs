use super::*;

#[test]
fn livekit_config_clone_roundtrips() {
    let config = LiveKitConfig {
        api_key: LiveKitApiKey::new("APIkey123").unwrap(),
        api_secret: LiveKitApiSecret::new("test-secret").unwrap(),
        subject_prefix: DottedNatsToken::new("livekit").unwrap(),
        stream_name: NatsToken::new("LIVEKIT").unwrap(),
        stream_max_age: StreamMaxAge::from_secs(3600).unwrap(),
        nats_ack_timeout: NonZeroDuration::from_secs(10).unwrap(),
        token_leeway: NonZeroDuration::from_secs(60).unwrap(),
    };

    let clone = config.clone();
    assert_eq!(clone.api_key.as_str(), "APIkey123");
    assert_eq!(clone.subject_prefix.as_str(), "livekit");
    assert_eq!(clone.stream_name.as_str(), "LIVEKIT");
}
