use std::sync::Arc;

use trogon_sandbox_contract::DomainPattern;
use trogon_sandbox_protocol::SentinelRegistry;

use super::*;
use crate::tls_target::TlsTarget;

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

const HOST: &str = "api.example.com";
const REAL: &str = "sk-live-0123456789abcdef";

fn hosts(host: &str) -> TestResult<InjectHosts> {
    Ok(InjectHosts::new(vec![DomainPattern::new(host)?])?)
}

fn bindings() -> TestResult<(RuntimeBindings, SecretSubstitution)> {
    let substitution = SecretSubstitution::new(Arc::new(SentinelRegistry::new()));
    Ok((RuntimeBindings::new(substitution.clone(), hosts(HOST)?), substitution))
}

/// What the proxy forwards for a request body sent to `host`.
fn forwarded(substitution: &SecretSubstitution, host: &str, body: &str) -> TestResult<String> {
    let scope = substitution
        .scope_for(&TlsTarget::new(host, 443))
        .ok_or("expected a scope")?;
    let mut scanner = scope.scanner();
    let mut out = Vec::new();
    scanner.feed(body.as_bytes(), &mut out);
    scanner.finish(&mut out);
    Ok(String::from_utf8(out)?)
}

#[test]
fn a_binding_added_at_runtime_is_substituted_at_its_hosts_only() -> TestResult<()> {
    let (bindings, substitution) = bindings()?;
    assert!(!substitution.covers(HOST, 443));

    let bound = bindings.bind("key-1", "API_TOKEN", "vault-item/a", RealValue::new(REAL.to_owned()))?;

    assert!(substitution.covers(HOST, 443));
    assert_eq!(bound.variable(), "API_TOKEN");
    assert_eq!(bound.name().as_str(), "vault.API_TOKEN");
    assert!(bound.sentinel().as_str().starts_with("fake_value_"));
    assert_ne!(bound.sentinel().as_str(), REAL);
    let body = format!("token={}", bound.sentinel());
    assert_eq!(forwarded(&substitution, HOST, &body)?, format!("token={REAL}"));
    assert!(!substitution.covers("elsewhere.example.net", 443));
    Ok(())
}

#[test]
fn a_repeat_of_a_key_returns_the_same_binding_and_registers_nothing_twice() -> TestResult<()> {
    let (bindings, substitution) = bindings()?;
    let first = bindings.bind("key-1", "API_TOKEN", "vault-item/a", RealValue::new(REAL.to_owned()))?;

    let again = bindings.bind("key-1", "API_TOKEN", "vault-item/a", RealValue::new(REAL.to_owned()))?;

    assert_eq!(first, again);
    assert_eq!(format!("{substitution:?}"), "SecretSubstitution { bindings: 1 }");
    assert_eq!(
        bindings.environment(),
        vec![("API_TOKEN".to_owned(), first.sentinel().clone())]
    );
    Ok(())
}

#[test]
fn a_repeat_needs_no_value() -> TestResult<()> {
    let (bindings, _) = bindings()?;
    let first = bindings.bind("key-1", "API_TOKEN", "vault-item/a", RealValue::new(REAL.to_owned()))?;

    assert_eq!(bindings.existing("key-1", "API_TOKEN", "vault-item/a")?, Some(first));
    assert_eq!(bindings.existing("key-2", "API_TOKEN", "vault-item/a")?, None);
    Ok(())
}

#[test]
fn existing_rejects_a_key_reused_for_another_variable_or_secret() -> TestResult<()> {
    let (bindings, _) = bindings()?;
    let first = bindings.bind("key-1", "API_TOKEN", "vault-item/a", RealValue::new(REAL.to_owned()))?;

    assert_eq!(bindings.existing("key-1", "API_TOKEN", "vault-item/a")?, Some(first));
    assert_eq!(
        bindings.existing("key-1", "OTHER", "vault-item/a"),
        Err(RuntimeBindError::KeyReused)
    );
    assert_eq!(
        bindings.existing("key-1", "API_TOKEN", "vault-item/b"),
        Err(RuntimeBindError::KeyReused)
    );
    Ok(())
}

#[test]
fn a_key_reused_for_something_else_is_refused() -> TestResult<()> {
    let (bindings, _) = bindings()?;
    bindings.bind("key-1", "API_TOKEN", "vault-item/a", RealValue::new(REAL.to_owned()))?;

    let other_variable = bindings.bind("key-1", "OTHER", "vault-item/a", RealValue::new(REAL.to_owned()));
    let other_secret = bindings.bind("key-1", "API_TOKEN", "vault-item/b", RealValue::new(REAL.to_owned()));

    assert_eq!(other_variable, Err(RuntimeBindError::KeyReused));
    assert_eq!(other_secret, Err(RuntimeBindError::KeyReused));
    Ok(())
}

#[test]
fn a_new_key_for_a_bound_variable_keeps_the_sentinel_and_takes_the_new_value() -> TestResult<()> {
    let (bindings, substitution) = bindings()?;
    let first = bindings.bind("key-1", "API_TOKEN", "vault-item/a", RealValue::new(REAL.to_owned()))?;

    let second = bindings.bind(
        "key-2",
        "API_TOKEN",
        "vault-item/a",
        RealValue::new("sk-live-rotated-value-9".to_owned()),
    )?;

    assert_eq!(first.sentinel(), second.sentinel());
    let body = format!("token={}", first.sentinel());
    assert_eq!(forwarded(&substitution, HOST, &body)?, "token=sk-live-rotated-value-9");
    Ok(())
}

#[test]
fn an_empty_value_and_a_bad_variable_name_are_refused() -> TestResult<()> {
    let (bindings, _) = bindings()?;

    assert_eq!(
        bindings.bind("key-1", "API_TOKEN", "vault-item/a", RealValue::new(String::new())),
        Err(RuntimeBindError::EmptyValue)
    );
    assert!(matches!(
        bindings.bind("key-2", "not a name", "vault-item/a", RealValue::new(REAL.to_owned())),
        Err(RuntimeBindError::InvalidVariable(_))
    ));
    Ok(())
}

#[test]
fn a_binding_the_lease_spec_declared_is_never_overwritten() -> TestResult<()> {
    let mut registry = SentinelRegistry::new();
    registry.register(
        SecretName::new("vault.API_TOKEN")?,
        RealValue::new("from-the-spec-value".to_owned()),
        hosts(HOST)?,
    );
    let substitution = SecretSubstitution::new(Arc::new(registry));
    let bindings = RuntimeBindings::new(substitution, hosts(HOST)?);

    let result = bindings.bind("key-1", "API_TOKEN", "vault-item/a", RealValue::new(REAL.to_owned()));

    assert_eq!(result, Err(RuntimeBindError::NameTaken));
    Ok(())
}

#[test]
fn the_number_of_runtime_bindings_is_bounded() -> TestResult<()> {
    let (bindings, _) = bindings()?;
    for index in 0..MAX_RUNTIME_BINDINGS {
        bindings.bind(
            &format!("key-{index}"),
            &format!("VAR_{index}"),
            "vault-item/a",
            RealValue::new(REAL.to_owned()),
        )?;
    }

    let result = bindings.bind("one-more", "ONE_MORE", "vault-item/a", RealValue::new(REAL.to_owned()));

    assert_eq!(result, Err(RuntimeBindError::TooMany));
    Ok(())
}

#[test]
fn a_connection_in_flight_keeps_the_registry_it_started_with() -> TestResult<()> {
    let (bindings, substitution) = bindings()?;
    let first = bindings.bind("key-1", "API_TOKEN", "vault-item/a", RealValue::new(REAL.to_owned()))?;
    let scope = substitution
        .scope_for(&TlsTarget::new(HOST, 443))
        .ok_or("expected a scope")?;

    let second = bindings.bind(
        "key-2",
        "OTHER_TOKEN",
        "vault-item/b",
        RealValue::new("sk-live-other-value-77".to_owned()),
    )?;

    let mut scanner = scope.scanner();
    let mut out = Vec::new();
    let body = format!("a={} b={}", first.sentinel(), second.sentinel());
    scanner.feed(body.as_bytes(), &mut out);
    scanner.finish(&mut out);
    assert_eq!(String::from_utf8(out)?, format!("a={REAL} b={}", second.sentinel()));
    Ok(())
}
