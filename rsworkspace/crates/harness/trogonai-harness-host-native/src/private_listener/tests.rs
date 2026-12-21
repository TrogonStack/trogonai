use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::{PrivateListenerError, PrivateListeners, Received};

use super::NativePrivateListeners;

/// A short socket path; see [`crate::scratch::ShortSocket`].
struct ShortSocket(crate::scratch::ShortSocket);

impl ShortSocket {
    fn new() -> Self {
        Self(crate::scratch::ShortSocket::new("trogonaipl"))
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

#[test]
fn a_bound_socket_is_owner_only() {
    let socket = ShortSocket::new();
    let path = socket.path();

    block_on(NativePrivateListeners::new().bind(path)).expect("the socket bound");

    let mode = std::fs::metadata(path).expect("the socket exists").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn nothing_is_listening_where_nothing_was_bound() {
    let socket = ShortSocket::new();
    let path = socket.path();

    let listening = block_on(NativePrivateListeners::new().is_listening(path)).expect("the probe ran");

    assert!(!listening);
}

#[test]
fn a_bound_socket_reports_a_listener_until_it_is_taken_down() {
    let socket = ShortSocket::new();
    let path = socket.path();
    let listener = block_on(NativePrivateListeners::new().bind(path)).expect("the socket bound");

    let listening = block_on(NativePrivateListeners::new().is_listening(path)).expect("the probe ran");
    assert!(listening);

    drop(listener);
}

#[test]
fn a_stale_socket_is_replaced_rather_than_refused() {
    let socket = ShortSocket::new();
    let path = socket.path();
    let first = block_on(NativePrivateListeners::new().bind(path)).expect("the first bind succeeded");
    drop(first);

    block_on(NativePrivateListeners::new().bind(path)).expect("a stale path was replaced, not refused");
}

#[test]
fn a_dial_to_a_bound_socket_succeeds_without_waiting_out_the_deadline() {
    let socket = ShortSocket::new();
    let path = socket.path();
    let listener = block_on(NativePrivateListeners::new().bind(path)).expect("the socket bound");

    block_on(NativePrivateListeners::new().connect(path, Duration::from_secs(5))).expect("the dial found the listener");

    drop(listener);
}

#[test]
fn a_dial_to_nothing_reports_no_listener_once_its_deadline_runs_out() {
    let socket = ShortSocket::new();
    let path = socket.path();

    let dialed = block_on(NativePrivateListeners::new().connect(path, Duration::from_millis(30)));

    assert_eq!(dialed.err(), Some(PrivateListenerError::NoListener));
}

#[test]
fn accept_answers_none_rather_than_blocking_past_its_deadline() {
    let socket = ShortSocket::new();
    let path = socket.path();
    let listener = block_on(NativePrivateListeners::new().bind(path)).expect("the socket bound");

    let accepted = block_on(listener.accept(Duration::from_millis(20))).expect("accept ran");

    assert!(accepted.is_none());
}

#[test]
fn a_send_timeout_does_not_stop_a_write_that_fits_inside_it() {
    let socket = ShortSocket::new();
    let path = socket.path();
    let listener = block_on(NativePrivateListeners::new().bind(path)).expect("the socket bound");

    let peer_path = path.to_path_buf();
    let peer = std::thread::spawn(move || {
        let mut stream = std::os::unix::net::UnixStream::connect(&peer_path).expect("the peer connected");
        let mut ack = [0_u8; 1];
        std::io::Read::read_exact(&mut stream, &mut ack).expect("the ack arrived");
    });

    let mut connection = block_on(listener.accept(Duration::from_secs(5)))
        .expect("accept ran")
        .expect("the peer's connection was accepted");
    connection
        .set_send_timeout(Duration::from_secs(5))
        .expect("the platform accepted the timeout");
    block_on(connection.respond(&[1])).expect("a write inside the timeout still succeeds");

    peer.join().expect("the peer thread did not panic");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn peer_owner_reports_the_accepting_process_own_credentials() {
    let socket = ShortSocket::new();
    let path = socket.path();
    let listener = block_on(NativePrivateListeners::new().bind(path)).expect("the socket bound");

    let peer_path = path.to_path_buf();
    let peer =
        std::thread::spawn(move || std::os::unix::net::UnixStream::connect(&peer_path).expect("the peer connected"));

    let connection = block_on(listener.accept(Duration::from_secs(5)))
        .expect("accept ran")
        .expect("the peer's connection was accepted");
    let owner = connection.peer_owner().expect("the platform answered");

    assert_eq!(owner.uid.get(), nix::unistd::getuid().as_raw());
    assert_eq!(
        owner.pid.map(trogonai_harness_host::ProcessId::get),
        i32::try_from(std::process::id()).ok()
    );

    drop(peer.join().expect("the peer thread did not panic"));
}

#[test]
fn a_connection_carries_the_bytes_its_peer_wrote_and_acks_back() {
    let socket = ShortSocket::new();
    let path = socket.path();
    let listener = block_on(NativePrivateListeners::new().bind(path)).expect("the socket bound");

    let peer_path = path.to_path_buf();
    let peer = std::thread::spawn(move || {
        let mut stream = std::os::unix::net::UnixStream::connect(&peer_path).expect("the peer connected");
        std::io::Write::write_all(&mut stream, b"marker-frame").expect("the peer wrote");
        let mut ack = [0_u8; 1];
        std::io::Read::read_exact(&mut stream, &mut ack).expect("the ack arrived");
        ack[0]
    });

    let mut connection = block_on(listener.accept(Duration::from_secs(5)))
        .expect("accept ran")
        .expect("the peer's connection was accepted");
    let frame = block_on(connection.receive_exact(12, Duration::from_secs(5))).expect("the frame arrived whole");
    assert_eq!(&frame, b"marker-frame");
    block_on(connection.respond(&[1])).expect("the ack was written");

    let ack = peer.join().expect("the peer thread did not panic");
    assert_eq!(ack, 1);
}

/// A terminal host answering `Action::Screen` writes the one frame that
/// does not fit a socket buffer: a blank 24x80 render snapshot serializes
/// to roughly 360KB. The accepting side has to block until that drains
/// rather than refuse it, which it only does if `accept` cleared the
/// non-blocking flag the polling listener carries and the BSDs pass down.
///
/// Read back in the shape `trogonai_harness_terminal::client::read_cancellable_frame`
/// reads: a fixed-size header, then a payload sized from it, both under
/// the far deadline that stands in for "no deadline".
#[test]
fn a_frame_larger_than_the_socket_buffer_is_written_whole_and_read_back_whole() {
    const HEADER_BYTES: usize = 28;
    const PAYLOAD_BYTES: usize = 368_066;
    const NO_DEADLINE: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 100);

    let socket = ShortSocket::new();
    let path = socket.path();
    let listener = block_on(NativePrivateListeners::new().bind(path)).expect("the socket bound");

    let responder = std::thread::spawn(move || {
        let mut accepted = block_on(listener.accept(Duration::from_secs(5)))
            .expect("accept ran")
            .expect("the dialer's connection was accepted");
        let mut frame = vec![1_u8; HEADER_BYTES];
        frame.extend_from_slice(&vec![7_u8; PAYLOAD_BYTES]);
        block_on(accepted.respond(&frame)).expect("the whole frame was written");
        std::thread::sleep(Duration::from_millis(200));
    });

    let mut dialed =
        block_on(NativePrivateListeners::new().connect(path, Duration::from_secs(5))).expect("the dialer connected");
    let header = block_on(dialed.receive_exact(HEADER_BYTES, NO_DEADLINE)).expect("the header arrives whole");
    assert_eq!(header.len(), HEADER_BYTES);
    let payload = block_on(dialed.receive_exact(PAYLOAD_BYTES, NO_DEADLINE))
        .expect("the payload the header announced arrives whole");

    assert_eq!(payload.len(), PAYLOAD_BYTES);
    responder.join().expect("the responder thread did not panic");
}

#[test]
fn receive_exact_times_out_on_a_short_frame_rather_than_hanging() {
    let socket = ShortSocket::new();
    let path = socket.path();
    let listener = block_on(NativePrivateListeners::new().bind(path)).expect("the socket bound");

    let peer_path = path.to_path_buf();
    let peer = std::thread::spawn(move || {
        let mut stream = std::os::unix::net::UnixStream::connect(&peer_path).expect("the peer connected");
        std::io::Write::write_all(&mut stream, b"short").expect("the peer wrote");
        std::thread::sleep(Duration::from_millis(200));
    });

    let mut connection = block_on(listener.accept(Duration::from_secs(5)))
        .expect("accept ran")
        .expect("the peer's connection was accepted");
    let outcome = block_on(connection.receive_exact(32, Duration::from_millis(50)));

    assert!(outcome.is_err(), "a short frame is not a whole one");
    let _ = peer.join();
}

#[test]
fn a_frame_a_peer_sent_before_hanging_up_is_still_read_whole() {
    let socket = ShortSocket::new();
    let path = socket.path();
    let listener = block_on(NativePrivateListeners::new().bind(path)).expect("the socket bound");

    let peer_path = path.to_path_buf();
    let peer = std::thread::spawn(move || {
        let mut stream = std::os::unix::net::UnixStream::connect(&peer_path).expect("the peer connected");
        std::io::Write::write_all(&mut stream, b"header-and-payload").expect("the peer wrote");
    });
    peer.join().expect("the peer wrote and hung up");

    let mut connection = block_on(listener.accept(Duration::from_secs(5)))
        .expect("accept ran")
        .expect("the peer's connection was accepted");
    let header =
        block_on(connection.receive_exact(6, Duration::from_secs(1))).expect("the header arrived before the hang-up");
    let payload =
        block_on(connection.receive_exact(12, Duration::from_secs(1))).expect("the payload arrived before the hang-up");
    let after = block_on(connection.receive(Duration::from_secs(1))).expect("receive ran");

    assert_eq!(header, b"header");
    assert_eq!(payload, b"-and-payload");
    assert_eq!(after, Received::Closed);
}

#[test]
fn a_quiet_relay_yields_and_then_reports_timed_out_rather_than_an_error() {
    let socket = ShortSocket::new();
    let path = socket.path();
    let listener = block_on(NativePrivateListeners::new().bind(path)).expect("the socket bound");

    let peer_path = path.to_path_buf();
    let peer = std::thread::spawn(move || {
        let _stream = std::os::unix::net::UnixStream::connect(&peer_path).expect("the peer connected");
        std::thread::sleep(Duration::from_millis(200));
    });

    let mut connection = block_on(listener.accept(Duration::from_secs(5)))
        .expect("accept ran")
        .expect("the peer's connection was accepted");
    let mut receive = connection.receive(Duration::from_millis(20));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());

    assert!(
        receive.as_mut().poll(&mut context).is_pending(),
        "a quiet relay hands the thread back before reporting the timeout"
    );
    assert_eq!(block_on(receive).expect("receive ran"), Received::TimedOut);
    let _ = peer.join();
}
