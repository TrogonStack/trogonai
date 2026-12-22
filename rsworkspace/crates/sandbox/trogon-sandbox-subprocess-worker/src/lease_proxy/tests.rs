use std::path::{Path, PathBuf};

#[cfg(unix)]
use trogon_sandbox_contract::NetworkPolicy;
use trogon_sandbox_egress_proxy::ingress::ListenAddress;
#[cfg(unix)]
use trogon_sandbox_egress_proxy::start_budget::READY_TIMEOUT;
#[cfg(target_os = "linux")]
use trogon_sandbox_egress_proxy::start_budget::{CpuUse, READY_CEILING};
use trogon_sandbox_protocol::RegistryHandoff;
use trogon_std::env::SystemEnv;

#[cfg(unix)]
use super::LeaseProxy;
use super::{BrokerEndpoint, CaFilePaths, LeaseProxyExtras, LeaseProxyToken, ProxyPaths, proxy_command};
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
    let Err(error) = outcome.ok_or("the failed start did not settle within the cleanup timeout")? else {
        return Err("a proxy that exited before serving was taken as serving".into());
    };
    assert!(error.to_string().contains("exited before serving"), "{error:#}");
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
