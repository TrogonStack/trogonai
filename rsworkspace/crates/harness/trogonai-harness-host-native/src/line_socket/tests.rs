use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;
use std::sync::mpsc;
use std::thread;

use futures_executor::block_on;

use super::*;
use crate::scratch::ShortSocket;

fn short_socket() -> ShortSocket {
    ShortSocket::new("trogonails")
}

/// Accepts one connection, reports the line it read, and answers after
/// `answer_after` (or never, for `None`).
fn peer(socket: &ShortSocket, answer_after: Option<Duration>) -> mpsc::Receiver<String> {
    let listener = UnixListener::bind(socket.path()).expect("the test socket binds");
    let (sender, received) = mpsc::channel();
    thread::spawn(move || {
        let (stream, _) = listener.accept().expect("the exchange connects");
        let mut reader = BufReader::new(stream.try_clone().expect("the stream clones"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("the line arrives");
        sender.send(line).expect("the test is still listening");
        match answer_after {
            Some(delay) => {
                thread::sleep(delay);
                let mut stream = stream;
                let _ = stream.write_all(b"{\"id\":\"1\",\"result\":{}}\n");
            }
            // Hold the connection open and silent past any budget.
            None => thread::sleep(Duration::from_secs(2)),
        }
    });
    received
}

#[test]
fn a_line_reaches_the_peer_and_its_answer_is_awaited() {
    let socket = short_socket();
    let received = peer(&socket, Some(Duration::from_millis(50)));
    let started = Instant::now();
    block_on(NativeLineSocket::new().exchange(socket.path(), "{\"id\":\"1\"}\n", Duration::from_secs(1)))
        .expect("the exchange completes");
    assert!(started.elapsed() >= Duration::from_millis(50));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(received.recv().unwrap(), "{\"id\":\"1\"}\n");
}

#[test]
fn a_silent_peer_costs_the_budget_and_is_not_a_failure() {
    let socket = short_socket();
    let _received = peer(&socket, None);
    let started = Instant::now();
    block_on(NativeLineSocket::new().exchange(socket.path(), "{}", Duration::from_millis(100)))
        .expect("silence is not a failure");
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(100));
    assert!(elapsed < Duration::from_secs(1));
}

#[test]
fn nothing_listening_is_reported_as_not_connected() {
    let socket = short_socket();
    let error = block_on(NativeLineSocket::new().exchange(socket.path(), "{}", Duration::from_millis(100)))
        .expect_err("nothing is listening");
    assert_eq!(
        error,
        LineSocketError::NotConnected(socket.path().display().to_string())
    );
}

#[test]
fn the_line_is_newline_terminated_exactly_once() {
    for line in ["{\"a\":1}", "{\"a\":1}\n"] {
        let socket = short_socket();
        let received = peer(&socket, Some(Duration::ZERO));
        block_on(NativeLineSocket::new().exchange(socket.path(), line, Duration::from_secs(1)))
            .expect("the exchange completes");
        assert_eq!(received.recv().unwrap(), "{\"a\":1}\n");
    }
}

#[test]
fn a_peer_that_hangs_up_after_reading_has_still_taken_the_line() {
    let socket = short_socket();
    let listener = UnixListener::bind(socket.path()).expect("the test socket binds");
    let reader = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("the exchange connects");
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).expect("the line arrives");
        line
    });
    block_on(NativeLineSocket::new().exchange(socket.path(), "{}", Duration::from_secs(1)))
        .expect("a hangup after reading is not a failure");
    assert_eq!(reader.join().unwrap(), "{}\n");
}
