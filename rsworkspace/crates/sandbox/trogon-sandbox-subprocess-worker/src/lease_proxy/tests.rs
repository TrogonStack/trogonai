use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt as _;
#[cfg(unix)]
use trogon_sandbox_contract::NetworkPolicy;
use trogon_sandbox_egress_proxy::ingress::ListenAddress;
#[cfg(unix)]
use trogon_sandbox_egress_proxy::start_budget::READY_TIMEOUT;
#[cfg(target_os = "linux")]
use trogon_sandbox_egress_proxy::start_budget::{CpuUse, READY_CEILING};
use trogon_sandbox_protocol::RegistryHandoff;
use trogon_std::env::{InMemoryEnv, SystemEnv};

#[cfg(unix)]
use super::LeaseProxy;
use super::{
    BrokerEndpoint, CaFilePaths, LeaseProxyExtras, LeaseProxyToken, ProxyPaths, VAULT_INJECT_HOSTS_ENV,
    VAULT_SESSION_ID_ENV, VaultBindingWorkerConfig, proxy_command,
};
#[cfg(unix)]
use crate::constants::HANDOFF_CLEANUP_TIMEOUT;

/// A shell writes the script and closes it before returning, so no descriptor of this test is open for writing when a
/// concurrent spawn forks: an inherited one would make the script ETXTBSY for the child that execs it.
#[cfg(unix)]
fn write_executable(path: &Path, body: &str) -> Result<(), Box<dyn std::error::Error>> {
    let written = std::process::Command::new("/bin/sh")
        .args(["-c", "printf '%s' \"$1\" > \"$0\" && chmod 700 \"$0\""])
        .arg(path)
        .arg(body)
        .status()?;
    if !written.success() {
        return Err(format!("writing {} failed: {written}", path.display()).into());
    }
    Ok(())
}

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
        vault: None,
    };
    let command = proxy_command(Path::new("/bin/proxyd"), &paths(), &token, &extras, Some(7), &SystemEnv)?;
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
    let command = proxy_command(Path::new("/bin/proxyd"), &paths(), &token, &extras, None, &SystemEnv)?;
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
    let command = proxy_command(Path::new("/bin/proxyd"), &paths(), &token, &extras, None, &SystemEnv)?;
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
    let Err(_error) = LeaseProxy::spawn(&hung, &NetworkPolicy::DenyAll).await else {
        return Err("a proxy that only sleeps was taken as serving".into());
    };
    // The real moments its few instructions waited for a CPU are excused; the rest of the ceiling is not.
    assert!(
        started.elapsed() >= READY_TIMEOUT && started.elapsed() < READY_TIMEOUT * 2,
        "{:?}",
        started.elapsed()
    );
    Ok(())
}

/// The clock is paused; a blocking wait for the child's pid keeps it from advancing until the child has run.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_failed_start_kills_the_proxy_and_removes_its_directory() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let hung = dir.path().join("proxyd");
    write_executable(
        &hung,
        "#!/bin/sh\nd=$(dirname \"$0\")\nprintf '%s\\n' \"$$\" > \"$d/pid\"\nprintf '%s\\n' \"$EGRESS_PROXY_POLICY_FILE\" > \"$d/policy\"\nexec sleep 300\n",
    )?;

    let pidfile = dir.path().join("pid");
    let policyfile = dir.path().join("policy");
    let waiting = {
        let pidfile = pidfile.clone();
        let policyfile = policyfile.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            for _ in 0..1000 {
                // The shell creates each file before writing it, so an empty one is not written yet.
                if let (Ok(pid), Ok(policy)) = (std::fs::read_to_string(&pidfile), std::fs::read_to_string(&policyfile))
                    && !pid.trim().is_empty()
                    && !policy.trim().is_empty()
                {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err("the hung proxy did not write its pid and policy path".to_string())
        })
    };
    let started = tokio::time::Instant::now();
    let spawn = tokio::spawn({
        let hung = hung.clone();
        async move { LeaseProxy::spawn(&hung, &NetworkPolicy::DenyAll).await }
    });
    waiting.await??;
    let pid: u32 = std::fs::read_to_string(&pidfile)?.trim().parse()?;
    let policy = std::fs::read_to_string(&policyfile)?;
    let Err(_error) = spawn.await? else {
        return Err("a proxy that only sleeps was taken as serving".into());
    };
    assert!(
        started.elapsed() >= READY_TIMEOUT && started.elapsed() < READY_TIMEOUT * 2,
        "{:?}",
        started.elapsed()
    );
    assert!(
        // SAFETY: signal 0 checks for the process without touching its memory.
        unsafe { libc::kill(pid as libc::pid_t, 0) } != 0,
        "the failed proxy process {pid} is still alive"
    );
    assert!(
        !Path::new(policy.trim()).parent().is_some_and(Path::exists),
        "the failed proxy's directory {} is still there",
        policy.trim()
    );
    Ok(())
}

/// A proxy whose threads waited longer than the ready timeout for a CPU is not failed at that timeout.
#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn a_proxy_waiting_for_a_cpu_is_not_failed_at_the_ready_timeout() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join(crate::constants::SOCKET_NAME);
    let child = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exec sleep 300"])
        .kill_on_drop(true)
        .spawn()?;
    let mut proxy = LeaseProxy {
        _dir: tempfile::tempdir()?,
        socket: socket.clone(),
        token: LeaseProxyToken::parse("abc123")?,
        ca_file: None,
        child,
        cpu_use: |_| CpuUse::new(std::time::Duration::ZERO, READY_CEILING, false),
    };
    let serve = tokio::spawn({
        let socket = socket.clone();
        async move {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            let listener = std::os::unix::net::UnixListener::bind(&socket)?;
            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
            Ok::<_, std::io::Error>(listener)
        }
    });
    let started = tokio::time::Instant::now();
    let result = proxy.wait_until_serving().await;
    let listener = serve.await??;
    result?;
    assert!(
        started.elapsed() >= std::time::Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    drop(listener);
    proxy.stop().await;
    Ok(())
}

/// Without scheduler evidence the wall timeout still applies, and the error says what the threads did.
#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn missing_scheduler_evidence_keeps_the_wall_timeout() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join(crate::constants::SOCKET_NAME);
    let child = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exec sleep 300"])
        .kill_on_drop(true)
        .spawn()?;
    let mut proxy = LeaseProxy {
        _dir: tempfile::tempdir()?,
        socket,
        token: LeaseProxyToken::parse("abc123")?,
        ca_file: None,
        child,
        cpu_use: |_| CpuUse::default(),
    };
    let started = tokio::time::Instant::now();
    let _error = proxy
        .wait_until_serving()
        .await
        .err()
        .ok_or("a proxy without scheduler evidence was taken as serving")?;
    assert!(
        started.elapsed() >= READY_TIMEOUT && started.elapsed() < READY_TIMEOUT * 2,
        "{:?}",
        started.elapsed()
    );
    proxy.stop().await;
    Ok(())
}

/// The supported proxy reads its handoff before serving and never forks, but `spawn_with` takes any binary: a
/// descendant that keeps the read end must not hold the worker past the cleanup timeout when the start failed.
#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn a_descendant_holding_the_secret_pipe_cannot_block_a_failed_start() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let hung = dir.path().join("proxyd");
    write_executable(
        &hung,
        "#!/bin/sh\nd=$(dirname \"$0\")\nprintf '%s\\n' \"$$\" > \"$d/pid\"\nsleep 300 &\nprintf '%s\\n' \"$!\" > \"$d/descendant\"\nexit 0\n",
    )?;

    // The shell's background `sleep` inherits the secret pipe's read end, which arrives without FD_CLOEXEC.
    let pidfile = dir.path().join("pid");
    let descendant_file = dir.path().join("descendant");
    let waiting = {
        let pidfile = pidfile.clone();
        let descendant_file = descendant_file.clone();
        tokio::task::spawn_blocking(move || -> Result<u32, String> {
            let exited = |pid: u32| {
                match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                    // A zombie is gone for this purpose: nothing running can hold the read end open.
                    Ok(stat) => stat
                        .rsplit_once(')')
                        .is_some_and(|(_, after)| after.trim_start().starts_with('Z')),
                    Err(_) => true,
                }
            };
            for _ in 0..2000 {
                let (Ok(main), Ok(descendant)) = (
                    std::fs::read_to_string(&pidfile),
                    std::fs::read_to_string(&descendant_file),
                ) else {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                };
                let Ok(main) = main.trim().parse::<u32>() else {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                };
                let Ok(descendant) = descendant.trim().parse::<u32>() else {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                };
                if exited(main) {
                    return Ok(descendant);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err("the proxy never exited after handing its secret pipe to a descendant".to_string())
        })
    };
    let extras = LeaseProxyExtras {
        secrets: Some(RegistryHandoff::from_wire("x".repeat(256 * 1024))),
        ..LeaseProxyExtras::default()
    };
    let (settled, mut result) = tokio::sync::oneshot::channel();
    tokio::spawn({
        let hung = hung.clone();
        async move {
            let _ = settled.send(LeaseProxy::spawn_with(&hung, &NetworkPolicy::DenyAll, extras).await);
        }
    });
    let descendant = waiting.await??;
    // The blocked writer keeps the paused clock from advancing on its own, so the test moves it by hand.
    let started = tokio::time::Instant::now();
    let mut outcome = None;
    for _ in 0..(HANDOFF_CLEANUP_TIMEOUT.as_millis() / 100) * 4 {
        tokio::time::advance(std::time::Duration::from_millis(100)).await;
        if let Ok(result) = result.try_recv() {
            outcome = Some(result);
            break;
        }
    }
    let Err(_error) = outcome.ok_or("the failed start did not settle within the cleanup timeout")? else {
        return Err("a proxy that exited before serving was taken as serving".into());
    };
    assert!(
        started.elapsed() >= HANDOFF_CLEANUP_TIMEOUT && started.elapsed() < HANDOFF_CLEANUP_TIMEOUT * 2,
        "{:?}",
        started.elapsed()
    );
    // The writer is still blocked on the read end the descendant kept, so the start stopped waiting for it.
    // SAFETY: signal 0 checks for the process without touching its memory.
    assert_eq!(unsafe { libc::kill(descendant as libc::pid_t, 0) }, 0);
    // SAFETY: the descendant is this test's own leftover; killing it lets the detached writer finish.
    unsafe { libc::kill(descendant as libc::pid_t, libc::SIGKILL) };
    Ok(())
}
fn vault_worker_config() -> VaultBindingWorkerConfig {
    VaultBindingWorkerConfig {
        nats_url: "nats://vault:4222".to_string(),
        nats_creds_file: Some(PathBuf::from("/creds/vault.creds")),
        openbao_addr: "https://bao:8200".to_string(),
        openbao_allow_plaintext: false,
        openbao_token_env: "WORKER_BAO_TOKEN".to_string(),
    }
}

fn vault_spec_env() -> std::collections::BTreeMap<String, String> {
    [
        (VAULT_SESSION_ID_ENV, "session-1"),
        (VAULT_INJECT_HOSTS_ENV, "api.example.com, *.example.org"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect()
}

fn command_view(command: &tokio::process::Command) -> (String, Vec<String>) {
    let std_command = command.as_std();
    let mut args = format!("{:?}", std_command.get_program());
    for arg in std_command.get_args() {
        args.push_str(&format!(" {arg:?}"));
    }
    let envs = std_command
        .get_envs()
        .map(|(key, value)| format!("{key:?}={value:?}"))
        .collect();
    (args, envs)
}

#[test]
fn the_daemon_gets_the_vault_env_when_the_worker_is_configured() -> Result<(), Box<dyn std::error::Error>> {
    let token = LeaseProxyToken::parse("abc123")?;
    let env = InMemoryEnv::new();
    env.set("WORKER_BAO_TOKEN", "bao-token-value");
    let lease_id = trogon_sandbox_contract::LeaseId::new("lease-9");
    let vault = vault_worker_config().endpoint_for(&vault_spec_env(), &lease_id)?;
    let extras = LeaseProxyExtras {
        vault,
        ..LeaseProxyExtras::default()
    };
    let command = proxy_command(Path::new("/bin/proxyd"), &paths(), &token, &extras, None, &env)?;
    let (args, envs) = command_view(&command);
    for expected in [
        "\"EGRESS_PROXY_VAULT_BINDING_NATS_URL\"=Some(\"nats://vault:4222\")",
        "\"EGRESS_PROXY_VAULT_BINDING_NATS_CREDS_FILE\"=Some(\"/creds/vault.creds\")",
        "\"EGRESS_PROXY_VAULT_BINDING_SESSION_ID\"=Some(\"session-1\")",
        "\"EGRESS_PROXY_VAULT_BINDING_LEASE_ID\"=Some(\"lease-9\")",
        "\"EGRESS_PROXY_VAULT_BINDING_INJECT_HOSTS\"=Some(\"api.example.com,*.example.org\")",
        "\"EGRESS_PROXY_VAULT_BINDING_OPENBAO_ADDR\"=Some(\"https://bao:8200\")",
        "\"EGRESS_PROXY_VAULT_BINDING_OPENBAO_TOKEN\"=Some(\"bao-token-value\")",
    ] {
        assert!(envs.contains(&expected.to_string()), "{expected} missing from {envs:?}");
    }
    assert!(
        !envs.iter().any(|entry| entry.contains("ALLOW_PLAINTEXT")),
        "plaintext is off unless configured"
    );
    assert!(
        !args.contains("bao-token-value"),
        "the token must not be on argv: {args}"
    );
    assert!(!format!("{extras:?}").contains("bao-token-value"));
    Ok(())
}

#[test]
fn the_daemon_gets_no_vault_env_when_the_lease_names_no_session() -> Result<(), Box<dyn std::error::Error>> {
    let token = LeaseProxyToken::parse("abc123")?;
    let lease_id = trogon_sandbox_contract::LeaseId::new("lease-9");
    let vault = vault_worker_config().endpoint_for(&std::collections::BTreeMap::new(), &lease_id)?;
    assert!(vault.is_none());
    let extras = LeaseProxyExtras {
        vault,
        ..LeaseProxyExtras::default()
    };
    let command = proxy_command(
        Path::new("/bin/proxyd"),
        &paths(),
        &token,
        &extras,
        None,
        &InMemoryEnv::new(),
    )?;
    let (_, envs) = command_view(&command);
    assert!(
        !envs.iter().any(|entry| entry.contains("VAULT_BINDING")),
        "no vault env expected: {envs:?}"
    );
    Ok(())
}

#[test]
fn a_missing_token_variable_stops_the_proxy_from_starting() -> Result<(), Box<dyn std::error::Error>> {
    let token = LeaseProxyToken::parse("abc123")?;
    let lease_id = trogon_sandbox_contract::LeaseId::new("lease-9");
    let extras = LeaseProxyExtras {
        vault: vault_worker_config().endpoint_for(&vault_spec_env(), &lease_id)?,
        ..LeaseProxyExtras::default()
    };
    let result = proxy_command(
        Path::new("/bin/proxyd"),
        &paths(),
        &token,
        &extras,
        None,
        &InMemoryEnv::new(),
    );
    let error = result.err().ok_or("expected an error")?.to_string();
    assert!(error.contains("WORKER_BAO_TOKEN"), "{error}");
    assert!(vault_worker_config().ensure_token_is_set(&InMemoryEnv::new()).is_err());
    Ok(())
}

#[test]
fn a_half_specified_binding_or_an_unconfigured_worker_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let lease_id = trogon_sandbox_contract::LeaseId::new("lease-9");
    let mut only_session = vault_spec_env();
    only_session.remove(VAULT_INJECT_HOSTS_ENV);
    assert!(vault_worker_config().endpoint_for(&only_session, &lease_id).is_err());
    let mut only_hosts = vault_spec_env();
    only_hosts.remove(VAULT_SESSION_ID_ENV);
    assert!(vault_worker_config().endpoint_for(&only_hosts, &lease_id).is_err());
    assert!(super::refuse_unconfigured(&vault_spec_env()).is_err());
    assert!(super::refuse_unconfigured(&std::collections::BTreeMap::new()).is_ok());
    Ok(())
}

#[test]
fn resolve_for_lease_refuses_an_unconfigured_worker_and_builds_the_endpoint_for_a_configured_one()
-> Result<(), Box<dyn std::error::Error>> {
    let lease_id = trogon_sandbox_contract::LeaseId::new("lease-10");
    let none = std::collections::BTreeMap::new();
    assert!(super::resolve_for_lease(None, &none, &lease_id)?.is_none());
    assert!(super::resolve_for_lease(None, &vault_spec_env(), &lease_id).is_err());
    let config = vault_worker_config();
    assert!(super::resolve_for_lease(Some(&config), &none, &lease_id)?.is_none());
    assert!(
        super::resolve_for_lease(Some(&config), &vault_spec_env(), &lease_id)?.is_some(),
        "a configured worker serves a lease naming a session"
    );
    Ok(())
}

#[test]
fn a_vault_lease_is_refused_where_no_lease_proxy_runs() -> Result<(), Box<dyn std::error::Error>> {
    let lease_id = trogon_sandbox_contract::LeaseId::new("lease-11");
    let endpoint = vault_worker_config().endpoint_for(&vault_spec_env(), &lease_id)?;
    let error = super::require_lease_proxy(endpoint.as_ref(), false, "this fence")
        .err()
        .ok_or("expected a refusal")?
        .to_string();
    assert!(error.contains("this fence"), "{error}");
    assert!(super::require_lease_proxy(endpoint.as_ref(), true, "this fence").is_ok());
    assert!(super::require_lease_proxy(None, false, "this fence").is_ok());
    Ok(())
}

#[test]
fn the_worker_flags_build_the_config_and_check_the_token_variable() -> Result<(), Box<dyn std::error::Error>> {
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        vault: super::VaultBindingArgs,
    }

    let off = Cli::try_parse_from(["worker"])?;
    assert!(off.vault.into_config(&InMemoryEnv::new())?.is_none());

    let flags = [
        "worker",
        "--vault-binding-nats-url=nats://vault:4222",
        "--vault-binding-openbao-addr=https://bao:8200",
        "--vault-binding-openbao-token-env=WORKER_BAO_TOKEN",
    ];
    let on = Cli::try_parse_from(flags)?;
    assert!(
        on.vault.into_config(&InMemoryEnv::new()).is_err(),
        "the token variable is unset"
    );
    let env = InMemoryEnv::new();
    env.set("WORKER_BAO_TOKEN", "token-under-test");
    let config = Cli::try_parse_from(flags)?
        .vault
        .into_config(&env)?
        .ok_or("expected a config")?;
    assert_eq!(config.openbao_token_env, "WORKER_BAO_TOKEN");

    let no_addr = Cli::try_parse_from(["worker", "--vault-binding-nats-url=nats://vault:4222"])?;
    assert!(no_addr.vault.into_config(&env).is_err());
    assert!(Cli::try_parse_from(["worker", "--vault-binding-openbao-addr=https://bao:8200"]).is_err());
    Ok(())
}

#[test]
fn a_vault_binding_makes_the_command_trust_the_ca_even_under_a_pass_through_policy()
-> Result<(), Box<dyn std::error::Error>> {
    let lease_id = trogon_sandbox_contract::LeaseId::new("lease-9");
    let policy = trogon_sandbox_contract::NetworkPolicy::DenyAll;

    let plain = LeaseProxyExtras::default();
    assert!(!plain.exposes_ca(&policy), "a plain allowlist lease needs no CA");

    let vault = vault_worker_config().endpoint_for(&vault_spec_env(), &lease_id)?;
    assert!(vault.is_some());
    let bound = LeaseProxyExtras {
        vault,
        ..LeaseProxyExtras::default()
    };
    assert!(
        bound.exposes_ca(&policy),
        "the proxy terminates the inject hosts, so the CA must be trusted"
    );

    let no_session = vault_worker_config().endpoint_for(&std::collections::BTreeMap::new(), &lease_id)?;
    let unbound = LeaseProxyExtras {
        vault: no_session,
        ..LeaseProxyExtras::default()
    };
    assert!(
        !unbound.exposes_ca(&policy),
        "a lease that names no vault session stays without a CA"
    );
    Ok(())
}
