//! Reading the violation reporting and decider settings from the environment.

use super::*;

/// A configuration that reports violations for `lease-1`, plus `extra`.
pub(super) fn decider_env(extra: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
    let mut pairs = vec![
        (POLICY_FILE_ENV_VAR, "/policy.json"),
        (VIOLATION_NATS_URL_ENV_VAR, "nats://localhost:4222"),
        (VIOLATION_LEASE_ID_ENV_VAR, "lease-1"),
    ];
    pairs.extend_from_slice(extra);
    env_map(&pairs)
}

#[test]
fn violation_events_config_requires_both_vars() -> TestResult {
    let get_env = env_map(&[
        (POLICY_FILE_ENV_VAR, "/policy.json"),
        (VIOLATION_NATS_URL_ENV_VAR, "nats://localhost:4222"),
    ]);
    let read_file = file_map(&[("/policy.json", r#""allow_all""#)]);
    let err = load_config(get_env, read_file).err().ok_or("expected an error")?;
    assert!(err.contains(VIOLATION_LEASE_ID_ENV_VAR));
    Ok(())
}

#[test]
fn violation_events_config_parses_when_both_vars_set() -> TestResult {
    let get_env = env_map(&[
        (POLICY_FILE_ENV_VAR, "/policy.json"),
        (VIOLATION_NATS_URL_ENV_VAR, "nats://localhost:4222"),
        (VIOLATION_LEASE_ID_ENV_VAR, "lease-1"),
    ]);
    let read_file = file_map(&[("/policy.json", r#""allow_all""#)]);
    let config = load_config(get_env, read_file)?;
    assert_eq!(
        config.violation_events,
        Some(ViolationEventsConfig {
            nats_url: "nats://localhost:4222".to_string(),
            nats_creds_file: None,
            lease_id: LeaseId::new("lease-1"),
        })
    );
    Ok(())
}

#[test]
fn the_nats_creds_files_are_read_for_the_broker_and_the_violation_events() -> TestResult {
    let get_env = env_map(&[
        (POLICY_FILE_ENV_VAR, "/policy.json"),
        (CREDENTIAL_BROKER_NATS_URL_ENV_VAR, "nats://broker:4222"),
        (CREDENTIAL_BROKER_TENANT_ID_ENV_VAR, "tenant-1"),
        (CREDENTIAL_BROKER_NATS_CREDS_FILE_ENV_VAR, "/creds/broker.creds"),
        (VIOLATION_NATS_URL_ENV_VAR, "nats://localhost:4222"),
        (VIOLATION_LEASE_ID_ENV_VAR, "lease-1"),
        (VIOLATION_NATS_CREDS_FILE_ENV_VAR, "/creds/violation.creds"),
    ]);
    let read_file = file_map(&[("/policy.json", r#""allow_all""#)]);
    let config = load_config(get_env, read_file)?;
    assert_eq!(
        config.credential_broker.and_then(|broker| broker.nats_creds_file),
        Some(std::path::PathBuf::from("/creds/broker.creds"))
    );
    assert_eq!(
        config.violation_events.and_then(|events| events.nats_creds_file),
        Some(std::path::PathBuf::from("/creds/violation.creds"))
    );
    Ok(())
}

#[test]
fn decider_is_off_unless_a_timeout_is_set() -> TestResult {
    let read_file = file_map(&[("/policy.json", r#""allow_all""#)]);
    let config = load_config(decider_env(&[]), read_file)?;
    assert_eq!(config.decider, None);
    Ok(())
}

#[test]
fn decider_config_reads_timeout_and_defaults_the_cap() -> TestResult {
    let read_file = file_map(&[("/policy.json", r#""allow_all""#)]);
    let config = load_config(decider_env(&[(DECIDER_TIMEOUT_MS_ENV_VAR, "1500")]), read_file)?;
    assert_eq!(
        config.decider,
        Some(DeciderConfig {
            lease_id: LeaseId::new("lease-1"),
            limits: DeciderLimits {
                timeout: Duration::from_millis(1500),
                max_in_flight: DeciderLimits::default().max_in_flight,
            },
        })
    );
    Ok(())
}

#[test]
fn decider_config_reads_the_in_flight_cap() -> TestResult {
    let read_file = file_map(&[("/policy.json", r#""allow_all""#)]);
    let config = load_config(
        decider_env(&[
            (DECIDER_TIMEOUT_MS_ENV_VAR, "1000"),
            (DECIDER_MAX_IN_FLIGHT_ENV_VAR, "4"),
        ]),
        read_file,
    )?;
    assert_eq!(config.decider.ok_or("expected a value")?.limits.max_in_flight, 4);
    Ok(())
}

#[test]
fn decider_config_rejects_unusable_values() -> TestResult {
    let cases: [&[(&str, &str)]; 3] = [
        &[(DECIDER_TIMEOUT_MS_ENV_VAR, "0")],
        &[(DECIDER_TIMEOUT_MS_ENV_VAR, "soon")],
        &[
            (DECIDER_TIMEOUT_MS_ENV_VAR, "1000"),
            (DECIDER_MAX_IN_FLIGHT_ENV_VAR, "0"),
        ],
    ];
    for extra in cases {
        let read_file = file_map(&[("/policy.json", r#""allow_all""#)]);
        assert!(load_config(decider_env(extra), read_file).is_err());
    }
    Ok(())
}

#[test]
fn decider_config_needs_the_violation_nats_settings() -> TestResult {
    let get_env = env_map(&[
        (POLICY_FILE_ENV_VAR, "/policy.json"),
        (DECIDER_TIMEOUT_MS_ENV_VAR, "1000"),
    ]);
    let read_file = file_map(&[("/policy.json", r#""allow_all""#)]);
    let err = load_config(get_env, read_file).err().ok_or("expected an error")?;
    assert!(err.contains(VIOLATION_NATS_URL_ENV_VAR));
    Ok(())
}
