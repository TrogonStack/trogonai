use super::*;

fn required() -> Config {
    Config {
        name: "contract".to_string(),
        subjects: vec!["contract.>".to_string()],
        retention: RetentionPolicy::Limits,
        allow_atomic_publish: true,
        ..Default::default()
    }
}

#[test]
fn stream_contract_requires_limits_retention() {
    let mut actual = required();
    actual.retention = RetentionPolicy::WorkQueue;

    assert!(matches!(
        validate_stream_contract(&required(), &actual),
        Err(StreamConfigMismatchError::Retention { .. })
    ));
}

#[test]
fn stream_contract_requires_atomic_publish() {
    let mut actual = required();
    actual.allow_atomic_publish = false;

    assert!(matches!(
        validate_stream_contract(&required(), &actual),
        Err(StreamConfigMismatchError::AllowAtomicPublish { .. })
    ));
}

#[test]
fn stream_contract_requires_the_configured_subject() {
    let mut actual = required();
    actual.subjects = vec!["other.>".to_string()];

    assert!(matches!(
        validate_stream_contract(&required(), &actual),
        Err(StreamConfigMismatchError::MissingSubject { .. })
    ));
}
