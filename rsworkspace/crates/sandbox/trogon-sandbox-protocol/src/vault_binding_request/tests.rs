use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn a_lease_without_the_reserved_keys_is_allowed() {
    assert!(refuse_vault_binding(ProviderKind::Modal, &env(&[("A", "b")]), "why").is_ok());
}

#[test]
fn either_reserved_key_is_refused_even_when_empty() -> TestResult {
    for key in [VAULT_SESSION_ID_ENV, VAULT_INJECT_HOSTS_ENV] {
        let error = refuse_vault_binding(ProviderKind::Modal, &env(&[(key, "")]), "no proxy")
            .err()
            .ok_or("a vault key must be refused")?;
        assert_eq!(error.provider(), ProviderKind::Modal);
        assert_eq!(error.reason(), "no proxy");
    }
    Ok(())
}

#[test]
fn the_refusal_does_not_carry_the_value() -> TestResult {
    let error = refuse_vault_binding(ProviderKind::E2b, &env(&[(VAULT_SESSION_ID_ENV, "session-xyz")]), "why")
        .err()
        .ok_or("refused")?;
    assert!(!format!("{error} {error:?}").contains("session-xyz"));
    Ok(())
}

#[test]
fn only_the_two_reserved_names_are_vault_keys() {
    assert!(is_vault_binding_key(VAULT_SESSION_ID_ENV));
    assert!(is_vault_binding_key(VAULT_INJECT_HOSTS_ENV));
    assert!(!is_vault_binding_key("TROGON_VAULT"));
}
