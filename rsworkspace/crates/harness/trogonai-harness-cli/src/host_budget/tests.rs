use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixListener;

use super::hold;

/// One fake daemon connection: reads the hold request and grants it.
fn grant(
    listener: &UnixListener,
) -> (
    std::os::unix::net::UnixStream,
    BufReader<std::os::unix::net::UnixStream>,
    String,
) {
    let (stream, _) = listener.accept().unwrap();
    let mut lines = BufReader::new(stream.try_clone().unwrap());
    let mut request = String::new();
    lines.read_line(&mut request).unwrap();
    (&stream)
        .write_all(b"{\"event\":\"granted\",\"lease\":1,\"cpu\":1}\n")
        .unwrap();
    (stream, lines, request)
}

#[test]
fn holds_a_lease_for_this_process_until_it_exits_and_across_a_daemon_restart() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s");
    let listener = UnixListener::bind(&socket).unwrap();
    let daemon = std::thread::spawn(move || {
        let (stream, mut lines, request) = grant(&listener);
        // The lease lasts while the connection stays open.
        stream
            .set_read_timeout(Some(std::time::Duration::from_millis(300)))
            .unwrap();
        let mut more = String::new();
        let still_open = lines
            .read_line(&mut more)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock);
        // The daemon restarts: the harness asks the next one for the same lease.
        drop((stream, lines));
        let (_stream, _lines, again) = grant(&listener);
        (request, still_open, again)
    });

    assert!(hold(&socket, 1024, std::path::Path::new("/work")));
    let (request, still_open, again) = daemon.join().unwrap();
    let request: serde_json::Value = serde_json::from_str(&request).unwrap();
    assert_eq!(request["op"], "hold");
    assert_eq!(request["mem_mb"], 1024);
    assert_eq!(request["cwd"], "/work");
    assert!(still_open, "the harness let go of its lease");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&again).unwrap(), request);
    // One lease per process.
    assert!(!hold(&socket, 1024, std::path::Path::new("/work")));
}

#[test]
fn runs_unmanaged_with_no_daemon() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!hold(&dir.path().join("none"), 1024, dir.path()));
}
