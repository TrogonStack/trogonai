//! That the guest has no way to the public network. Each check first shows that this machine has one, so that a run
//! without a network fails and does not pass for a closed guest.

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs as _};
use std::time::Duration;

use crate::constants::{HTTP_SERVER, SSH_SERVER};
use crate::support::{Folders, Host, TestResult};

/// The first bytes `server` sends to this machine after `request`.
fn answer(server: SocketAddr, request: &str) -> TestResult<String> {
    let mut stream = TcpStream::connect_timeout(&server, Duration::from_secs(10))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.write_all(request.as_bytes())?;
    let mut start = [0; 4];
    stream.read_exact(&mut start)?;
    Ok(String::from_utf8_lossy(&start).into_owned())
}

fn this_machine_has_a_network() -> TestResult {
    assert_eq!(answer(SSH_SERVER, "")?, "SSH-");
    assert_eq!(answer(HTTP_SERVER, "GET / HTTP/1.0\r\n\r\n")?, "HTTP");
    assert!(("example.com", 80).to_socket_addrs()?.next().is_some());
    Ok(())
}

/// A connect alone proves nothing: wasmkernel's own network stack accepts on ports 80 and 443 to read the name the
/// guest asks for, and only then refuses. So these checks count what comes back.
fn nothing_comes_back(host: &mut Host) -> TestResult {
    let (ssh, http) = (SSH_SERVER.ip(), HTTP_SERVER.ip());
    for (what, script) in [
        (
            "a server that speaks first",
            format!("sleep 5 | timeout 8 nc -w 5 {ssh} 22 | wc -c"),
        ),
        (
            "an HTTP request",
            format!(r"(printf 'GET / HTTP/1.0\r\n\r\n'; sleep 5) | timeout 8 nc -w 5 {http} 80 | wc -c"),
        ),
        (
            "an HTTPS request",
            "wget -T 5 -qO- https://example.com/ 2>/dev/null | wc -c".into(),
        ),
        (
            "a resolver of its own",
            format!("nslookup -timeout=1 example.com {http} | grep -c '^Name:'"),
        ),
        ("the guest's resolver", "nslookup example.com | grep -c '^Name:'".into()),
    ] {
        assert_eq!(host.sh(&script)?, "0\n", "{what}");
    }
    Ok(())
}

#[test]
#[ignore = "needs public network access and a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn a_guest_gets_nothing_from_the_public_network() -> TestResult {
    this_machine_has_a_network()?;
    let folders = Folders::new()?;
    nothing_comes_back(&mut folders.start("state", &[])?)
}
