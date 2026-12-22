use crate::guest_link::{GUEST_ADDR, GUEST_MAC, guest_ip_boot_arg};
use trogon_sandbox_contract::{DomainPattern, DomainRule, DomainRuleAction};
use trogon_sandbox_egress_proxy::credential_source::UnconfiguredCredentialSource;
use trogon_sandbox_egress_proxy::start_budget::{CpuUse, READY_CEILING, READY_TIMEOUT};

use super::*;

/// A shell writes the script and closes it before returning, so no descriptor of this test is open for writing when a
/// concurrent spawn forks: an inherited one would make the script ETXTBSY for the child that execs it.
#[cfg(unix)]
fn write_executable(path: &std::path::Path, body: &str) -> Result<(), Box<dyn std::error::Error>> {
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

#[test]
fn the_guest_is_configured_by_the_kernel_command_line() {
    assert_eq!(
        guest_ip_boot_arg(),
        "ip=172.16.0.2::172.16.0.1:255.255.255.252::eth0:off"
    );
}

#[test]
fn the_helper_script_pins_the_guest_identity_the_vmm_is_given() {
    let script = include_str!("../../scripts/fc-netns");
    assert!(script.contains(&format!("GUEST_ADDR=\"{GUEST_ADDR}\"")));
    assert!(script.contains(&format!("GUEST_MAC=\"{GUEST_MAC}\"")));
    assert!(script.contains("iifname \"$TAP\" ip saddr $GUEST_ADDR ip daddr"));
    assert!(script.contains("hook ingress device \"$TAP\" priority -500"));
    assert!(script.contains("ether type { 8021q, 8021ad } counter name \"spoofed\" drop"));
    assert!(script.contains("ether saddr != $GUEST_MAC counter name \"spoofed\" drop"));
    assert!(script.contains("net.ipv4.conf.$TAP.rp_filter=1"));
}

#[test]
fn the_helper_script_answers_check_with_the_level_the_worker_requires() {
    let script = include_str!("../../scripts/fc-netns");
    assert!(script.contains("ANTI_SPOOF_LEVEL=1"));
    assert!(script.contains("echo \"anti-spoof $ANTI_SPOOF_LEVEL\""));
    assert!(script.contains("nft -j list counter netdev sandbox_l2 spoofed"));
    assert_eq!(ANTI_SPOOF_REPLY, "anti-spoof 1");
}

#[test]
fn an_old_or_mismatched_helper_is_refused_with_a_reason() -> Result<(), Box<dyn std::error::Error>> {
    assert!(check_reply(Ok("anti-spoof 1\n")).is_ok());
    let old = check_reply(Err("exited 2: fc-netns: usage: fc-netns up|exec|down|list ..."))
        .err()
        .ok_or("expected an error")?;
    assert!(old.contains("does not answer `check`"));
    let other = check_reply(Ok("anti-spoof 0")).err().ok_or("expected an error")?;
    assert!(other.contains("anti-spoof 0") && other.contains("anti-spoof 1"));
    Ok(())
}

#[test]
fn namespace_names_carry_the_prefix_and_refuse_what_the_helper_would() -> Result<(), Box<dyn std::error::Error>> {
    let prefix = NetnsPrefix::new("sbxfc-")?;
    let name = NetnsName::for_lease(&prefix, &LeaseId::new("01JABC"))?;
    assert_eq!(name.as_str(), "sbxfc-01JABC");
    assert!(NetnsName::for_lease(&prefix, &LeaseId::new("a/b")).is_err());
    assert!(NetnsName::for_lease(&prefix, &LeaseId::new("x".repeat(60))).is_err());
    Ok(())
}

#[test]
fn the_guest_env_points_both_cases_of_the_proxy_vars_at_the_relay() -> Result<(), Box<dyn std::error::Error>> {
    let token = ProxyToken::generate()?;
    let env = guest_proxy_env(&token);
    let url = format!("http://sandbox:{}@172.16.0.1:3128", token.expose());
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
        assert_eq!(env.get(name).map(String::as_str), Some(url.as_str()), "{name}");
    }
    assert_eq!(env.get("NO_PROXY").map(String::as_str), Some(NO_PROXY));
    Ok(())
}

#[test]
fn the_token_is_never_printed() -> Result<(), Box<dyn std::error::Error>> {
    let token = ProxyToken::generate()?;
    assert_eq!(token.expose().len(), TOKEN_BYTES * 2);
    assert!(!format!("{token:?}").contains(token.expose()));
    Ok(())
}

#[test]
fn allow_lists_are_enforceable_but_tls_interception_is_not() -> Result<(), Box<dyn std::error::Error>> {
    let allow = NetworkPolicy::UserDefined {
        rules: vec![DomainRule {
            domain: DomainPattern::new("example.com")?,
            action: DomainRuleAction::PassThrough,
        }],
        allow_ranges: vec![],
        deny_ranges: vec![],
        denied_domains: vec![],
        opaque_tunnels: trogon_sandbox_contract::OpaqueTunnelPolicy::Allow,
        request_rules: vec![],
    };
    assert!(enforceable(&allow).is_ok());
    assert!(enforceable(&NetworkPolicy::AllowAll).is_ok());
    Ok(())
}

#[tokio::test]
async fn a_credentialed_lease_gets_an_in_process_proxy_with_its_own_ca() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let state = crate::config::StateDir::new(tmp.path());
    let lease = LeaseId::new("lease1");
    std::fs::create_dir_all(tmp.path().join(lease.as_str()))?;
    let dir = VmDir::for_lease(&state, &lease)?;
    let credentials = LeaseCredentials::new(std::sync::Arc::new(UnconfiguredCredentialSource), vec![]);

    let mut proxy = Proxy::InProcess(InProcessProxy::spawn(&dir, &NetworkPolicy::AllowAll, credentials).await?);
    let socket = proxy_socket(&dir);
    assert!(
        std::fs::symlink_metadata(&socket).is_ok_and(|m| m.file_type().is_socket()),
        "the relay needs a socket to forward to"
    );
    let Proxy::InProcess(in_process) = &proxy else {
        return Err("unexpected variant".into());
    };
    let pem = in_process.server.as_ref().ok_or("proxy missing")?.ca_certificate_pem();
    assert!(pem.contains("BEGIN CERTIFICATE"));
    assert!(!pem.contains("PRIVATE KEY"));
    assert_eq!(proxy.token().expose().len(), TOKEN_BYTES * 2);
    proxy.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_policy_rewrite_replaces_the_whole_file() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join(POLICY_FILE);
    write_policy(&path, &NetworkPolicy::AllowAll).await?;
    write_policy(&path, &NetworkPolicy::DenyAll).await?;
    let read: NetworkPolicy = serde_json::from_slice(&std::fs::read(&path)?)?;
    assert_eq!(read, NetworkPolicy::DenyAll);
    assert!(!path.with_extension("json.next").exists());
    Ok(())
}

/// The clock is paused, so it jumps ahead whenever the test waits and the limit passes in an instant.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_hung_proxy_fails_at_the_ready_timeout() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let state = crate::config::StateDir::new(tmp.path());
    let lease = LeaseId::new("lease1");
    let dir = VmDir::for_lease(&state, &lease)?;
    dir.create().await?;
    let hung = tmp.path().join("proxyd");
    write_executable(&hung, "#!/bin/sh\nexec sleep 300\n")?;

    let started = tokio::time::Instant::now();
    let Err(error) = LeaseProxy::spawn(
        &EgressProxyBinary::new(hung.clone()),
        &dir,
        &NetworkPolicy::DenyAll,
        &SystemEnv,
    )
    .await
    else {
        return Err("a proxy that only sleeps was taken as serving".into());
    };
    assert!(matches!(error, ProviderError::Network(_)), "{error:?}");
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
async fn a_failed_proxy_start_kills_the_child() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let state = crate::config::StateDir::new(tmp.path());
    let lease = LeaseId::new("lease1");
    let dir = VmDir::for_lease(&state, &lease)?;
    dir.create().await?;
    let hung = tmp.path().join("proxyd");
    write_executable(
        &hung,
        "#!/bin/sh\nd=$(dirname \"$0\")\nprintf '%s\\n' \"$$\" > \"$d/pid\"\nexec sleep 300\n",
    )?;

    let pidfile = tmp.path().join("pid");
    let waiting = {
        let pidfile = pidfile.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            for _ in 0..1000 {
                // The shell creates the file before writing it, so an empty one is not written yet.
                if let Ok(pid) = std::fs::read_to_string(&pidfile)
                    && !pid.trim().is_empty()
                {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err("the hung proxy did not write its pid".to_string())
        })
    };
    let started = tokio::time::Instant::now();
    let spawn = tokio::spawn({
        let hung = hung.clone();
        let dir = dir.clone();
        async move {
            LeaseProxy::spawn(
                &EgressProxyBinary::new(hung.clone()),
                &dir,
                &NetworkPolicy::DenyAll,
                &SystemEnv,
            )
            .await
        }
    });
    waiting.await??;
    let pid: u32 = std::fs::read_to_string(&pidfile)?.trim().parse()?;
    let Err(error) = spawn.await? else {
        return Err("a proxy that only sleeps was taken as serving".into());
    };
    assert!(matches!(error, ProviderError::Network(_)), "{error:?}");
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
    Ok(())
}

/// A proxy whose threads waited longer than the ready timeout for a CPU is not failed at that timeout.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_proxy_waiting_for_a_cpu_is_not_failed_at_the_ready_timeout() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let socket = tmp.path().join(PROXY_SOCKET);
    let child = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exec sleep 300"])
        .kill_on_drop(true)
        .spawn()?;
    let mut proxy = LeaseProxy {
        child,
        token: ProxyToken::generate()?,
        policy_file: tmp.path().join(POLICY_FILE),
        cpu_use: |_| CpuUse::new(std::time::Duration::ZERO, READY_CEILING, false),
    };
    let serve = tokio::spawn({
        let socket = socket.clone();
        async move {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            std::os::unix::net::UnixListener::bind(&socket)
        }
    });
    let started = tokio::time::Instant::now();
    let result = proxy.wait_until_serving(&socket).await;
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
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn missing_scheduler_evidence_keeps_the_wall_timeout() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let socket = tmp.path().join(PROXY_SOCKET);
    let child = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exec sleep 300"])
        .kill_on_drop(true)
        .spawn()?;
    let mut proxy = LeaseProxy {
        child,
        token: ProxyToken::generate()?,
        policy_file: tmp.path().join(POLICY_FILE),
        cpu_use: |_| CpuUse::default(),
    };
    let started = tokio::time::Instant::now();
    let error = proxy
        .wait_until_serving(&socket)
        .await
        .err()
        .ok_or("a proxy without scheduler evidence was taken as serving")?;
    assert!(matches!(error, ProviderError::Network(_)), "{error:?}");
    assert!(
        started.elapsed() >= READY_TIMEOUT && started.elapsed() < READY_TIMEOUT * 2,
        "{:?}",
        started.elapsed()
    );
    proxy.stop().await;
    Ok(())
}
