//! What wasmkernel's `Egress::Policy` can and cannot confine, which is why the host ships `Egress::None`.
//!
//! A policy that names one host and port holds against every other way out, but wasmkernel refuses loopback, private
//! and own addresses below the policy, so it cannot name an egress proxy that runs next to the sandbox.

use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

use crate::support::{TestResult, kernels};
use wasmkernel_sandbox::{Cmd, Config, Egress, KernelSet, Kernels, Limits, Sandbox, Sandboxes};

/// A sandbox whose policy allows lookups of `host` and TCP connections to it on `port`, and nothing else.
fn sandbox(host: &str, port: u16) -> TestResult<(Sandboxes, Sandbox, tempfile::TempDir)> {
    let folder = tempfile::tempdir()?;
    let host = host.to_string();
    let sandboxes = Sandboxes::new(Config {
        kernels: Kernels::Set(KernelSet::from_dir(kernels()?)?),
        cache_dir: Some(folder.path().into()),
        egress: Egress::Policy(Arc::new(move |asked| {
            asked.host == host && (asked.scheme == "dns" || (asked.scheme == "tcp" && asked.port == port))
        })),
        ..Config::default()
    })?;
    let sandbox = sandboxes.open("egress")?;
    Ok((sandboxes, sandbox, folder))
}

fn sh(sandbox: &Sandbox, script: &str) -> TestResult<String> {
    let ran = sandbox.run(Cmd::new(script).fresh().root(), Limits::time(Duration::from_secs(30)))?;
    Ok(String::from_utf8(ran.stdout)?)
}

#[test]
#[ignore = "needs public network access and a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn a_policy_for_one_public_endpoint_refuses_everything_else() -> TestResult {
    let (_sandboxes, sandbox, _folder) = sandbox("github.com", 22)?;
    let banner = "| timeout 8 nc -w 5";
    assert_eq!(
        sh(&sandbox, &format!("sleep 5 {banner} github.com 22 | head -c 4"))?,
        "SSH-"
    );
    // gitlab.com's address, which answers with a banner of its own when it can be reached.
    let elsewhere = "172.65.251.78";
    for (what, script) in [
        ("another port", format!("echo {banner} github.com 443 | wc -c")),
        (
            "plain HTTP to the name",
            "wget -T 5 -qO- http://github.com/ 2>/dev/null | wc -c".into(),
        ),
        ("an address", format!("sleep 5 {banner} {elsewhere} 22 | wc -c")),
        (
            "an address under the allowed name",
            format!("echo '{elsewhere} github.com' >> /etc/hosts; sleep 5 {banner} github.com 22 | wc -c"),
        ),
        (
            "an address behind the allowed Host header",
            format!(r"printf 'GET / HTTP/1.0\r\nHost: github.com\r\n\r\n' {banner} 1.1.1.1 80 | wc -c"),
        ),
        ("another name", "nslookup gitlab.com | grep -c '^Name:'".into()),
        (
            "a name below the allowed one",
            "nslookup leak.github.com | grep -c '^Name:'".into(),
        ),
        (
            "another resolver",
            "nslookup -timeout=1 github.com 1.1.1.1 | grep -c '^Name:'".into(),
        ),
    ] {
        assert_eq!(sh(&sandbox, &script)?, "0\n", "{what}");
    }
    Ok(())
}

#[test]
#[ignore = "needs public network access and a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn a_policy_cannot_name_a_proxy_on_this_machine() -> TestResult {
    let proxy = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let port = proxy.local_addr()?.port();
    let outward = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    outward.connect((Ipv4Addr::new(1, 1, 1, 1), 9))?;
    let own = outward.local_addr()?.ip().to_string();
    TcpStream::connect((own.as_str(), port))?;
    proxy.accept()?;
    proxy.set_nonblocking(true)?;
    // sslip.io resolves a name that spells an address to that address.
    for name in ["localhost".to_string(), format!("{}.sslip.io", own.replace('.', "-"))] {
        let (_sandboxes, sandbox, _folder) = sandbox(&name, port)?;
        for address in [name.as_str(), own.as_str(), "127.0.0.1", "10.0.2.2"] {
            sh(&sandbox, &format!("echo hi | timeout 5 nc -w 3 {address} {port}"))?;
        }
    }
    assert!(proxy.accept().is_err(), "the guest reached this machine");
    Ok(())
}
