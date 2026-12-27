use std::collections::HashMap;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
    let map: HashMap<String, String> = pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    move |key| map.get(key).cloned()
}

const FULL: [(&str, &str); 6] = [
    (VAULT_BINDING_NATS_URL_ENV_VAR, "nats://localhost:4222"),
    (VAULT_BINDING_SESSION_ID_ENV_VAR, "session-1"),
    (VAULT_BINDING_LEASE_ID_ENV_VAR, "lease-1"),
    (VAULT_BINDING_INJECT_HOSTS_ENV_VAR, "api.example.com, *.example.org"),
    (VAULT_BINDING_OPENBAO_ADDR_ENV_VAR, "https://bao.example.com"),
    (VAULT_BINDING_OPENBAO_TOKEN_ENV_VAR, "token-value"),
];

fn without(name: &str) -> Vec<(&'static str, &'static str)> {
    FULL.iter().copied().filter(|(key, _)| *key != name).collect()
}

#[test]
fn off_when_nothing_is_set() -> TestResult {
    assert_eq!(VaultBindingConfig::from_env(&env(&[]), None)?, None);
    Ok(())
}

#[test]
fn a_dependent_variable_without_the_url_is_an_error() {
    let err = VaultBindingConfig::from_env(&env(&[(VAULT_BINDING_SESSION_ID_ENV_VAR, "s")]), None).err();
    assert!(err.is_some_and(|err| err.contains(VAULT_BINDING_NATS_URL_ENV_VAR)));
}

#[test]
fn parses_the_full_configuration_without_keeping_the_token() -> TestResult {
    let config = VaultBindingConfig::from_env(&env(&FULL), None)?.ok_or("expected a config")?;
    assert_eq!(config.session_id, "session-1");
    assert_eq!(config.lease_id, LeaseId::new("lease-1"));
    assert_eq!(config.inject_hosts.hosts().len(), 2);
    assert!(!config.openbao_allow_plaintext);
    assert!(!format!("{config:?}").contains("token-value"));
    Ok(())
}

#[test]
fn every_required_variable_is_required() {
    for name in [
        VAULT_BINDING_SESSION_ID_ENV_VAR,
        VAULT_BINDING_INJECT_HOSTS_ENV_VAR,
        VAULT_BINDING_OPENBAO_ADDR_ENV_VAR,
        VAULT_BINDING_OPENBAO_TOKEN_ENV_VAR,
    ] {
        let err = VaultBindingConfig::from_env(&env(&without(name)), None).err();
        assert!(err.is_some_and(|err| err.contains(name)), "{name}");
    }
}

#[test]
fn the_lease_falls_back_to_the_violation_events_lease() -> TestResult {
    let events = ViolationEventsConfig {
        nats_url: "nats://localhost:4222".to_owned(),
        nats_creds_file: None,
        lease_id: LeaseId::new("lease-v"),
    };
    let pairs = without(VAULT_BINDING_LEASE_ID_ENV_VAR);
    let config = VaultBindingConfig::from_env(&env(&pairs), Some(&events))?.ok_or("expected a config")?;
    assert_eq!(config.lease_id, LeaseId::new("lease-v"));
    let err = VaultBindingConfig::from_env(&env(&pairs), None).err();
    assert!(err.is_some_and(|err| err.contains(VIOLATION_LEASE_ID_ENV_VAR)));
    Ok(())
}

#[test]
fn empty_hosts_and_bad_plaintext_flag_are_errors() {
    let mut pairs = without(VAULT_BINDING_INJECT_HOSTS_ENV_VAR);
    pairs.push((VAULT_BINDING_INJECT_HOSTS_ENV_VAR, " , "));
    assert!(VaultBindingConfig::from_env(&env(&pairs), None).is_err());
    let mut pairs: Vec<_> = FULL.to_vec();
    pairs.push((VAULT_BINDING_OPENBAO_ALLOW_PLAINTEXT_ENV_VAR, "yes"));
    assert!(VaultBindingConfig::from_env(&env(&pairs), None).is_err());
}

#[cfg(not(feature = "vault-binding"))]
#[tokio::test]
async fn a_build_without_the_feature_refuses_instead_of_skipping() -> TestResult {
    use std::sync::Arc;
    use trogon_sandbox_egress_proxy::secret_substitution::SecretSubstitution;
    use trogon_sandbox_protocol::SentinelRegistry;
    let config = VaultBindingConfig::from_env(&env(&FULL), None)?.ok_or("expected a config")?;
    let result = config
        .start(SecretSubstitution::new(Arc::new(SentinelRegistry::new())), &env(&FULL))
        .await;
    assert!(result.is_err());
    Ok(())
}
