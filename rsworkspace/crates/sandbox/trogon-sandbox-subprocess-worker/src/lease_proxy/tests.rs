use std::path::{Path, PathBuf};

#[cfg(unix)]
use trogon_sandbox_contract::NetworkPolicy;
use trogon_sandbox_egress_proxy::ingress::ListenAddress;
use trogon_sandbox_egress_proxy::start_budget::READY_TIMEOUT;
#[cfg(target_os = "linux")]
use trogon_sandbox_egress_proxy::start_budget::{CpuUse, READY_CEILING};
use trogon_sandbox_protocol::RegistryHandoff;
use trogon_std::env::SystemEnv;

#[cfg(unix)]
use super::LeaseProxy;
use super::{BrokerEndpoint, CaFilePaths, LeaseProxyExtras, LeaseProxyToken, ProxyPaths, proxy_command};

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

/// The clock is paused; a blocking wait for the child's pid keeps it from advancing until the child has run.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_failed_start_kills_the_proxy_and_removes_its_directory() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir()?;
    let hung = dir.path().join("proxyd");
    std::fs::write(
        &hung,
        "#!/bin/sh\nd=$(dirname \"$0\")\nprintf '%s\\n' \"$$\" > \"$d/pid\"\nprintf '%s\\n' \"$EGRESS_PROXY_POLICY_FILE\" > \"$d/policy\"\nexec sleep 300\n",
    )?;
    std::fs::set_permissions(&hung, std::fs::Permissions::from_mode(0o700))?;

    let pidfile = dir.path().join("pid");
    let policyfile = dir.path().join("policy");
    let waiting = {
        let pidfile = pidfile.clone();
        let policyfile = policyfile.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            for _ in 0..1000 {
                if pidfile.is_file() && policyfile.is_file() {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err("the hung proxy did not write its pid and policy path".to_string())
        })
    };
    let spawn = tokio::spawn({
        let hung = hung.clone();
        async move { LeaseProxy::spawn(&hung, &NetworkPolicy::DenyAll).await }
    });
    waiting.await??;
    let pid: u32 = std::fs::read_to_string(&pidfile)?.trim().parse()?;
    let policy = std::fs::read_to_string(&policyfile)?;
    let Err(error) = spawn.await? else {
        return Err("a proxy that only sleeps was taken as serving".into());
    };
    assert!(error.to_string().contains("did not start serving"), "{error:#}");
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
    use std::os::unix::fs::PermissionsExt as _;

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
    let error = proxy
        .wait_until_serving()
        .await
        .err()
        .ok_or("a proxy without scheduler evidence was taken as serving")?;
    let message = error.to_string();
    assert!(message.contains("did not start serving"), "{message}");
    assert!(message.contains("for a CPU"), "{message}");
    assert!(
        started.elapsed() >= READY_TIMEOUT && started.elapsed() < READY_TIMEOUT * 2,
        "{:?}",
        started.elapsed()
    );
    proxy.stop().await;
    Ok(())
}
