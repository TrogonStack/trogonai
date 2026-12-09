use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixListener;

use super::hold;

#[test]
fn holds_a_lease_for_this_process_until_it_exits() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s");
    let listener = UnixListener::bind(&socket).unwrap();
    let daemon = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        let mut request = String::new();
        lines.read_line(&mut request).unwrap();
        (&stream)
            .write_all(b"{\"event\":\"granted\",\"lease\":1,\"cpu\":1}\n")
            .unwrap();
        // The lease lasts while the connection stays open.
        stream
            .set_read_timeout(Some(std::time::Duration::from_millis(300)))
            .unwrap();
        let mut more = String::new();
        let still_open = lines
            .read_line(&mut more)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock);
        (request, still_open)
    });

    assert!(hold(&socket, 1024, std::path::Path::new("/work")));
    let (request, still_open) = daemon.join().unwrap();
    let request: serde_json::Value = serde_json::from_str(&request).unwrap();
    assert_eq!(request["op"], "hold");
    assert_eq!(request["mem_mb"], 1024);
    assert_eq!(request["cwd"], "/work");
    assert!(still_open, "the harness let go of its lease");
    // One lease per process.
    assert!(!hold(&socket, 1024, std::path::Path::new("/work")));
}

#[test]
fn runs_unmanaged_with_no_daemon() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!hold(&dir.path().join("none"), 1024, dir.path()));
}
