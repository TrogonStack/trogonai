use super::*;
use crate::RealValue;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn round_trips_sentinels_and_never_carries_the_real_value() -> TestResult {
    let real = RealValue::new("sk-live-super-secret-value-0123456789".to_owned());
    let sentinel = Sentinel::mint(&real);
    let environment = RuntimeEnvironment::new([(EnvVarName::new("OPENAI_API_KEY")?, &sentinel)]);
    let payload = environment.encode();
    assert!(!String::from_utf8_lossy(&payload).contains(real.expose()));
    let decoded = RuntimeEnvironment::decode(&payload)?;
    assert_eq!(
        decoded.into_env(),
        vec![("OPENAI_API_KEY".to_owned(), sentinel.as_str().to_owned())]
    );
    Ok(())
}

#[test]
fn decode_rejects_a_value_that_is_not_a_sentinel() {
    let payload = br#"{"env":[["TOKEN","sk-live-real-looking-value"]]}"#;
    assert!(matches!(
        RuntimeEnvironment::decode(payload),
        Err(RuntimeEnvironmentError::NotASentinel { .. })
    ));
}

#[test]
fn decode_rejects_bad_names_and_garbage() {
    let bad_name = br#"{"env":[["1 BAD","fake_value_abc"]]}"#;
    assert!(matches!(
        RuntimeEnvironment::decode(bad_name),
        Err(RuntimeEnvironmentError::Variable(_))
    ));
    assert!(matches!(
        RuntimeEnvironment::decode(b"not json"),
        Err(RuntimeEnvironmentError::Malformed)
    ));
}

#[test]
fn empty_environment_round_trips() -> TestResult {
    let decoded = RuntimeEnvironment::decode(&RuntimeEnvironment::default().encode())?;
    assert!(decoded.is_empty());
    Ok(())
}
