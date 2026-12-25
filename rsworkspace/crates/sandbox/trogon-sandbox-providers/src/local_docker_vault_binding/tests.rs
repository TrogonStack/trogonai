use std::path::PathBuf;

use trogon_sandbox_contract::LeaseId;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TOKEN: &str = "hvs.not-a-real-token";

fn config(creds: Option<&str>) -> Result<VaultBindingSidecarConfig, &'static str> {
    Ok(VaultBindingSidecarConfig {
        nats_url: "nats://127.0.0.1:4222".to_owned(),
        nats_creds_file: creds.map(PathBuf::from),
        openbao_addr: "http://localhost:8200".to_owned(),
        openbao_allow_plaintext: true,
        openbao_token: OpenBaoToken::new(TOKEN).ok_or("a non-empty token")?,
    })
}

fn binding() -> Result<VaultBinding, serde_json::Error> {
    serde_json::from_value(
        serde_json::json!({"session_id":"session-1","inject_hosts":["api.example.com", "*.example.org"]}),
    )
}

#[test]
fn a_lease_without_a_session_gets_no_binding() -> TestResult {
    let lease = LeaseId::new("lease-1");
    let endpoint = config(None)?.endpoint_for(None, Some(&lease));
    assert!(matches!(endpoint, Ok(None)));
    Ok(())
}

#[test]
fn a_session_and_hosts_become_the_sidecar_environment() -> TestResult {
    let lease = LeaseId::new("lease-1");
    let endpoint = config(Some("/creds/vault.creds"))?
        .endpoint_for(Some(&binding()?), Some(&lease))?
        .ok_or("a binding")?;
    let env = endpoint.env();
    for expected in [
        "EGRESS_PROXY_VAULT_BINDING_NATS_URL=nats://host.docker.internal:4222",
        "EGRESS_PROXY_VAULT_BINDING_SESSION_ID=session-1",
        "EGRESS_PROXY_VAULT_BINDING_LEASE_ID=lease-1",
        "EGRESS_PROXY_VAULT_BINDING_INJECT_HOSTS=api.example.com,*.example.org",
        "EGRESS_PROXY_VAULT_BINDING_OPENBAO_ADDR=http://host.docker.internal:8200",
        "EGRESS_PROXY_VAULT_BINDING_OPENBAO_ALLOW_PLAINTEXT=true",
        "EGRESS_PROXY_VAULT_BINDING_NATS_CREDS_FILE=/etc/sandbox-egress-proxy-vault-nats.creds",
    ] {
        assert!(env.iter().any(|entry| entry == expected), "missing {expected}");
    }
    assert!(
        env.iter()
            .any(|entry| entry.starts_with("EGRESS_PROXY_VAULT_BINDING_OPENBAO_TOKEN="))
    );
    assert_eq!(
        endpoint.bind(),
        Some("/creds/vault.creds:/etc/sandbox-egress-proxy-vault-nats.creds:ro")
    );
    Ok(())
}

#[test]
fn without_a_creds_file_or_plaintext_flag_neither_is_set() -> TestResult {
    let mut config = config(None)?;
    config.openbao_allow_plaintext = false;
    let endpoint = config
        .endpoint_for(Some(&binding()?), Some(&LeaseId::new("lease-1")))?
        .ok_or("a binding")?;
    assert!(endpoint.bind().is_none());
    assert!(!endpoint.env().iter().any(|entry| entry.contains("CREDS_FILE")));
    assert!(!endpoint.env().iter().any(|entry| entry.contains("ALLOW_PLAINTEXT")));
    Ok(())
}

#[test]
fn a_binding_requires_a_lease_id() -> TestResult {
    assert_eq!(
        config(None)?.endpoint_for(Some(&binding()?), None).err(),
        Some(VaultBindingError::NeedsLeaseId)
    );
    Ok(())
}

#[test]
fn an_unconfigured_worker_refuses_a_lease_that_asks_for_a_binding() -> TestResult {
    assert!(refuse_unconfigured(None).is_ok());
    assert_eq!(
        refuse_unconfigured(Some(&binding()?)),
        Err(VaultBindingError::NotConfigured)
    );
    Ok(())
}

#[test]
fn the_token_never_prints() -> TestResult {
    let config = config(None)?;
    assert!(!format!("{config:?}").contains(TOKEN));
    let endpoint = config
        .endpoint_for(Some(&binding()?), Some(&LeaseId::new("lease-1")))?
        .ok_or("a binding")?;
    assert!(!format!("{endpoint:?}").contains(TOKEN));
    assert!(OpenBaoToken::new("").is_none());
    Ok(())
}
