use std::path::{Path, PathBuf};

#[cfg(unix)]
use trogon_sandbox_contract::NetworkPolicy;
use trogon_sandbox_egress_proxy::ingress::ListenAddress;
use trogon_sandbox_protocol::RegistryHandoff;
use trogon_std::env::SystemEnv;

#[cfg(unix)]
use super::LeaseProxy;
use super::{BrokerEndpoint, CaFilePaths, LeaseProxyExtras, LeaseProxyToken, ProxyPaths, proxy_command};
#[cfg(unix)]
use crate::constants::READY_TIMEOUT;

fn paths() -> ProxyPaths {
    ProxyPaths {
        policy_file: PathBuf::from("/p/policy.json"),
        ca_file: PathBuf::from("/p/ca.pem"),
        listen: ListenAddress::Unix(PathBuf::from("/p/proxy.sock")),
    }
}

#[test]
fn the_proxy_command_carries_only_a_descriptor_number_for_secrets() -> Result<(), Box<dyn std::error::Error>> {
    let secret = format!("tok_{}", "realvalue".repeat(2));
    let token = LeaseProxyToken::parse("abc123")?;
    let extras = LeaseProxyExtras {
        secrets: Some(RegistryHandoff::from_wire(secret.clone())),
        upstream_ca_bundle: None,
        broker: None,
        ca: None,
    };
    let command = proxy_command(Path::new("/bin/proxyd"), &paths(), &token, &extras, Some(7), &SystemEnv);
    let std_command = command.as_std();
    let mut seen = format!("{:?}", std_command.get_program());
    for arg in std_command.get_args() {
        seen.push_str(&format!(" {arg:?}"));
    }
    for (key, value) in std_command.get_envs() {
        seen.push_str(&format!(" {key:?}={value:?}"));
    }
    assert!(!seen.contains("realvalue"), "{seen}");
    assert!(seen.contains("\"EGRESS_PROXY_SECRETS_FD\"=Some(\"7\")"), "{seen}");
    assert!(!format!("{extras:?}").contains("realvalue"));
    Ok(())
}

#[test]
fn a_supplied_ca_reaches_the_proxy_as_file_paths() -> Result<(), Box<dyn std::error::Error>> {
    let token = LeaseProxyToken::parse("abc123")?;
    let extras = LeaseProxyExtras {
        ca: Some(CaFilePaths {
            cert: PathBuf::from("/ca/cert.pem"),
            key: PathBuf::from("/ca/key.pem"),
        }),
        ..LeaseProxyExtras::default()
    };
    let command = proxy_command(Path::new("/bin/proxyd"), &paths(), &token, &extras, None, &SystemEnv);
    let envs: Vec<_> = command
        .as_std()
        .get_envs()
        .map(|(key, value)| format!("{key:?}={value:?}"))
        .collect();
    assert!(envs.contains(&"\"EGRESS_PROXY_CA_CERT_FILE\"=Some(\"/ca/cert.pem\")".to_string()));
    assert!(envs.contains(&"\"EGRESS_PROXY_CA_KEY_FILE\"=Some(\"/ca/key.pem\")".to_string()));
    Ok(())
}

#[test]
fn the_broker_creds_file_reaches_the_proxy_as_a_path() -> Result<(), Box<dyn std::error::Error>> {
    let token = LeaseProxyToken::parse("abc123")?;
    let extras = LeaseProxyExtras {
        broker: Some(BrokerEndpoint {
            nats_url: "nats://broker:4222".to_string(),
            nats_creds_file: Some(PathBuf::from("/creds/worker.creds")),
            tenant: trogon_sandbox_contract::TenantId::new("tenant-1")?,
            fence: None,
        }),
        ..LeaseProxyExtras::default()
    };
    let command = proxy_command(Path::new("/bin/proxyd"), &paths(), &token, &extras, None, &SystemEnv);
    let envs: Vec<_> = command
        .as_std()
        .get_envs()
        .map(|(key, value)| format!("{key:?}={value:?}"))
        .collect();
    assert!(
        envs.contains(&"\"EGRESS_PROXY_CREDENTIAL_BROKER_NATS_CREDS_FILE\"=Some(\"/creds/worker.creds\")".to_string())
    );
    Ok(())
}

/// The clock is paused, so it jumps ahead whenever the test waits and the limit passes in an instant.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_hung_proxy_fails_at_the_ready_timeout() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let hung = dir.path().join("proxyd");
    // A shell writes it: a descriptor open for writing here could leak into a concurrent spawn and make it busy.
    let written = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            r##"printf "#!/bin/sh\nexec sleep 300\n" > "$0" && chmod 700 "$0""##,
        ])
        .arg(&hung)
        .status()?;
    assert!(written.success(), "{written}");

    let started = tokio::time::Instant::now();
    let Err(error) = LeaseProxy::spawn(&hung, &NetworkPolicy::DenyAll).await else {
        return Err("a proxy that only sleeps was taken as serving".into());
    };
    assert!(error.to_string().contains("did not start serving"), "{error:#}");
    // The real moments its few instructions waited for a CPU are excused; the rest of the ceiling is not.
    assert!(started.elapsed() < READY_TIMEOUT * 2, "{:?}", started.elapsed());
    Ok(())
}
