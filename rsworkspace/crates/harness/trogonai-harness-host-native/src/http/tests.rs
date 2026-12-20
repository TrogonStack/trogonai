use std::io::Write as _;
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;

use futures_executor::block_on;
use futures_util::StreamExt as _;

use super::*;
use std::future::Future as _;
use std::sync::atomic::{AtomicBool, Ordering};

const SIGNAL_WAIT: Duration = Duration::from_secs(5);

fn withholding_server() -> (String, mpsc::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let url = format!("http://{}/turn", listener.local_addr().expect("an address"));
    let (release, released) = mpsc::channel();

    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("a connection");
        let mut request = [0_u8; 1024];
        let _ = std::io::Read::read(&mut stream, &mut request);

        stream
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 8\r\n\r\n")
            .expect("a head");
        stream.flush().expect("a flushed head");

        let body = if released.recv_timeout(SIGNAL_WAIT).is_ok() {
            "streamed"
        } else {
            "TIMEDOUT"
        };
        stream.write_all(body.as_bytes()).expect("a body");
    });

    (url, release)
}

#[test]
fn successful_tail_drain_reads_no_more_than_its_byte_budget() {
    let mut reader = io::Cursor::new(vec![b'x'; 128 * 1024]);
    let already_discarded = CHUNK_BYTES;
    let budget = POOL_DRAIN_BUDGET.after_discarding(already_discarded);
    assert!(!drain_remaining(&mut reader, budget));
    assert_eq!(
        usize::try_from(reader.position()).unwrap() + already_discarded,
        POOL_DRAIN_BUDGET.bytes
    );
}

#[test]
fn successful_tail_drain_stops_at_eof_within_its_byte_budget() {
    let mut reader = io::Cursor::new(vec![b'x'; 24 * 1024]);
    assert!(drain_remaining(&mut reader, POOL_DRAIN_BUDGET));
    assert_eq!(reader.position(), 24 * 1024);
}

#[test]
fn a_response_is_answered_at_its_head_with_the_body_still_to_come() {
    let (url, release) = withholding_server();

    let transport = NativeHttpTransport::new();
    let response = block_on(transport.send(HttpRequest::get(url))).expect("a response");

    assert_eq!(response.status, 200);
    assert!(response.is_success());

    release.send(()).expect("the server still listening");

    let body = block_on(async {
        let mut collected = Vec::new();
        let mut stream = response.body;
        while let Some(chunk) = stream.next().await {
            collected.extend_from_slice(&chunk.expect("a chunk"));
        }
        collected
    });
    assert_eq!(String::from_utf8(body).expect("utf-8"), "streamed");
}

#[test]
fn pooled_requests_ask_for_keep_alive() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let url = format!("http://{}/turn", listener.local_addr().expect("an address"));
    let (seen, seen_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("a connection");
        let mut request = [0_u8; 4096];
        let read = std::io::Read::read(&mut stream, &mut request).expect("a request");
        let keep_alive = std::str::from_utf8(&request[..read])
            .is_ok_and(|text| text.to_ascii_lowercase().contains("connection: keep-alive"));
        seen.send(keep_alive).expect("a signal");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 2\r\n\r\nok")
            .expect("a response");
    });

    let pool = Arc::new(HttpPool::new());
    let transport = NativeHttpTransport::with_pool(pool);
    let response = block_on(transport.send(HttpRequest::post_json(url, "{}"))).expect("a response");
    assert!(seen_rx.recv_timeout(SIGNAL_WAIT).expect("a header check"));
    drop(response);
}

#[test]
fn unpooled_requests_do_not_ask_for_keep_alive() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let url = format!("http://{}/turn", listener.local_addr().expect("an address"));
    let (seen, seen_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("a connection");
        let mut request = [0_u8; 4096];
        let read = std::io::Read::read(&mut stream, &mut request).expect("a request");
        let keep_alive = std::str::from_utf8(&request[..read])
            .is_ok_and(|text| text.to_ascii_lowercase().contains("connection: keep-alive"));
        seen.send(keep_alive).expect("a signal");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 2\r\n\r\nok")
            .expect("a response");
    });

    let transport = NativeHttpTransport::new();
    let response = block_on(transport.send(HttpRequest::post_json(url, "{}"))).expect("a response");
    assert!(!seen_rx.recv_timeout(SIGNAL_WAIT).expect("a header check"));
    drop(response);
}

#[test]
fn a_request_with_no_url_is_refused_before_a_thread_is_started() {
    let transport = NativeHttpTransport::new();
    let error = block_on(transport.send(HttpRequest::get(""))).expect_err("a refusal");
    assert!(matches!(error, HttpError::InvalidRequest(_)));
}

fn assert_dropping_a_stalled_body_closes_the_peer(transport: NativeHttpTransport) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let url = format!("http://{}/stalled", listener.local_addr().expect("an address"));
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("the request connects");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("the fixture has a bounded read");
        stream
            .set_write_timeout(Some(SIGNAL_WAIT))
            .expect("the fixture has a bounded write");
        let mut request = Vec::new();
        let mut byte = [0_u8; 1];
        while !request.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).expect("the request head");
            request.push(byte[0]);
            assert!(request.len() < 64 * 1024);
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx")
            .expect("the head and first body byte");
        stream.flush().expect("the body byte is flushed");
        match stream.read(&mut byte) {
            Ok(0) => true,
            Err(error) => matches!(error.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe),
            Ok(_) => false,
        }
    });

    let response = block_on(transport.send(HttpRequest::get(url))).expect("the response head");
    let mut body = response.body;
    let first = block_on(body.next())
        .expect("the first body chunk")
        .expect("the first body chunk is valid");
    assert_eq!(first.as_ref(), b"x");
    drop(body);
    assert!(
        server.join().expect("the bounded fixture finishes"),
        "dropping the body must close a peer that sends no further bytes"
    );
}

#[test]
fn dropping_a_stalled_unpooled_body_closes_the_connection() {
    assert_dropping_a_stalled_body_closes_the_peer(NativeHttpTransport::new());
}

#[test]
fn dropping_a_stalled_pooled_body_closes_the_connection() {
    assert_dropping_a_stalled_body_closes_the_peer(NativeHttpTransport::with_pool(Arc::new(HttpPool::new())));
}

fn read_request_head(stream: &mut TcpStream) {
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(SIGNAL_WAIT)).unwrap();
    stream.set_write_timeout(Some(SIGNAL_WAIT)).unwrap();
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).expect("the request head");
        head.push(byte[0]);
        assert!(head.len() < 64 * 1024);
    }
}

fn collect_body(mut body: trogonai_harness_host::ResponseBody) -> Result<Vec<u8>, HttpError> {
    block_on(async {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            bytes.extend_from_slice(&chunk?);
        }
        Ok(bytes)
    })
}

#[test]
fn healthy_slow_bodies_outlive_cancellation_poll_intervals() {
    for transport in [
        NativeHttpTransport::new(),
        NativeHttpTransport::with_pool(Arc::new(HttpPool::new())),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/slow", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_request_head(&mut stream);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx")
                .unwrap();
            stream.flush().unwrap();
            std::thread::sleep(Duration::from_millis(450));
            stream.write_all(b"y").unwrap();
        });
        let response = block_on(transport.send(HttpRequest::get(url))).unwrap();
        assert_eq!(collect_body(response.body).unwrap(), b"xy");
        server.join().unwrap();
    }
}

fn deadline_body_error(transport: NativeHttpTransport) -> HttpError {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/deadline", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request_head(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx")
            .unwrap();
        stream.flush().unwrap();
        std::thread::sleep(Duration::from_millis(400));
        let _ = stream.write_all(b"y");
    });
    let response = block_on(transport.send(HttpRequest::get(url))).unwrap();
    let result = collect_body(response.body);
    server.join().unwrap();
    result.expect_err("the whole-request deadline must apply during the body")
}

#[test]
fn an_unpooled_body_keeps_the_real_global_timeout_reason() {
    assert!(matches!(
        deadline_body_error(NativeHttpTransport::with_timeout(Duration::from_millis(150))),
        HttpError::Transport { message, possibly_delivered: true }
            if message.contains("global")
    ));
}

#[test]
fn a_pooled_body_obeys_its_requested_global_deadline() {
    assert!(matches!(
        deadline_body_error(NativeHttpTransport::pooled_with_timeout(
            Arc::new(HttpPool::new()),
            Duration::from_millis(150),
        )),
        HttpError::Transport { message, possibly_delivered: true }
            if message.contains("global")
    ));
}

#[test]
fn dropping_a_pending_response_head_closes_the_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/head", listener.local_addr().unwrap());
    let (armed, armed_rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request_head(&mut stream);
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        armed.send(()).unwrap();
        let mut byte = [0];
        matches!(stream.read(&mut byte), Ok(0))
    });
    let transport = NativeHttpTransport::new();
    let mut send = Box::pin(transport.send(HttpRequest::get(url)));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(send.as_mut().poll(&mut context).is_pending());
    armed_rx.recv_timeout(SIGNAL_WAIT).unwrap();
    drop(send);
    assert!(server.join().unwrap(), "dropping the head future closes TCP");
}

#[test]
fn a_reused_connection_does_not_inherit_the_previous_body_drop() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/reuse", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        for _ in 0..2 {
            read_request_head(&mut stream);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .unwrap();
            stream.flush().unwrap();
        }
    });
    let transport = NativeHttpTransport::with_pool(Arc::new(HttpPool::new()));
    for _ in 0..2 {
        let response = block_on(transport.send(HttpRequest::get(&url))).unwrap();
        assert_eq!(collect_body(response.body).unwrap(), b"ok");
    }
    server.join().unwrap();
}

#[test]
fn cancelling_one_pooled_request_leaves_another_slow_request_alive() {
    let stalled_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let slow_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stalled_url = format!("http://{}/stalled", stalled_listener.local_addr().unwrap());
    let slow_url = format!("http://{}/slow", slow_listener.local_addr().unwrap());
    let (release, release_rx) = mpsc::channel();
    let stalled_server = std::thread::spawn(move || {
        let (mut stream, _) = stalled_listener.accept().unwrap();
        read_request_head(&mut stream);
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx")
            .unwrap();
        let mut byte = [0];
        matches!(stream.read(&mut byte), Ok(0))
    });
    let slow_server = std::thread::spawn(move || {
        let (mut stream, _) = slow_listener.accept().unwrap();
        read_request_head(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx")
            .unwrap();
        release_rx.recv_timeout(SIGNAL_WAIT).unwrap();
        stream.write_all(b"y").unwrap();
    });
    let transport = NativeHttpTransport::with_pool(Arc::new(HttpPool::new()));
    let mut stalled = block_on(transport.send(HttpRequest::get(stalled_url))).unwrap().body;
    let mut slow = block_on(transport.send(HttpRequest::get(slow_url))).unwrap().body;
    assert_eq!(block_on(stalled.next()).unwrap().unwrap(), b"x"[..]);
    assert_eq!(block_on(slow.next()).unwrap().unwrap(), b"x"[..]);
    drop(stalled);
    let closed = stalled_server.join().unwrap();
    release.send(()).unwrap();
    assert_eq!(collect_body(slow).unwrap(), b"y");
    slow_server.join().unwrap();
    assert!(closed, "only the cancelled connection closes");
}

fn read_tls_client_hello(stream: &mut TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(SIGNAL_WAIT)).unwrap();
    stream.set_write_timeout(Some(SIGNAL_WAIT)).unwrap();
    let mut header = [0_u8; 5];
    stream.read_exact(&mut header)?;
    assert_eq!(header[0], 22);
    let length = usize::from(u16::from_be_bytes([header[3], header[4]]));
    assert!(length < 64 * 1024);
    let mut hello = vec![0; length];
    stream.read_exact(&mut hello)
}

/// Sends a request whose TLS handshake never completes, and returns how it
/// failed and how many handshake fragments the peer sent before the client
/// closed the connection.
fn request_fed_tls_fragments(timeout: Duration) -> (HttpError, usize) {
    const FRAGMENT_GAP: Duration = Duration::from_millis(25);
    // Enough fragments to outlast the deadline many times over. A client that
    // ignores its deadline is cut off here and reports a closed connection.
    let fragment_limit = 16 * timeout.as_millis() / FRAGMENT_GAP.as_millis();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // An incomplete record keeps rustls inside complete_io without bypassing verification.
        if read_tls_client_hello(&mut stream).is_err() || stream.write_all(&[22, 3, 3, 0x40, 0]).is_err() {
            return 0;
        }
        (0..fragment_limit)
            .take_while(|_| {
                std::thread::sleep(FRAGMENT_GAP);
                stream.write_all(&[0]).is_ok()
            })
            .count()
    });
    let transport = NativeHttpTransport::with_timeout(timeout);
    let error = block_on(transport.send(HttpRequest::get(format!("https://{address}/fragmented")))).unwrap_err();
    // Frees a server still waiting for a client that never got to connect.
    drop(TcpStream::connect(address));
    (error, server.join().unwrap())
}

#[test]
fn tls_handshake_fragments_do_not_reset_the_global_deadline() {
    // The peer sends fragments until the client gives up, so a client whose
    // deadline each fragment pushed back would never time out.
    //
    // On a busy machine an attempt can end before the fragments flow. It says
    // nothing about them, so the next one gets twice as long.
    const FRAGMENTS_NEEDED: usize = 4;
    const ATTEMPTS: u32 = 8;

    let reached_the_fragments = (0..ATTEMPTS).any(|attempt| {
        let timeout = Duration::from_millis(150) * 2_u32.pow(attempt);
        let (error, fragments) = request_fed_tls_fragments(timeout);
        if fragments < FRAGMENTS_NEEDED {
            return false;
        }
        assert!(
            matches!(error, HttpError::Timeout),
            "{error:?} after {fragments} fragments with a deadline of {timeout:?}"
        );
        true
    });
    assert!(reached_the_fragments, "every attempt ended before the fragments flowed");
}

#[test]
fn dropping_a_tls_handshake_future_interrupts_fragment_reads() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}/fragmented", listener.local_addr().unwrap());
    let (armed, armed_rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_tls_client_hello(&mut stream).expect("the client hello");
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        stream.write_all(&[22, 3, 3, 0x40, 0, 0]).unwrap();
        let mut writer = stream.try_clone().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let writer_stopped = Arc::clone(&stopped);
        let fragments = std::thread::spawn(move || {
            for _ in 0..120 {
                if writer_stopped.load(Ordering::Acquire) || writer.write_all(&[0]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        });
        armed.send(()).unwrap();
        let mut byte = [0];
        let closed = match stream.read(&mut byte) {
            Ok(0) => true,
            Err(error) => matches!(error.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe),
            Ok(_) => false,
        };
        stopped.store(true, Ordering::Release);
        fragments.join().unwrap();
        closed
    });
    let transport = NativeHttpTransport::new();
    let mut send = Box::pin(transport.send(HttpRequest::get(url)));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(send.as_mut().poll(&mut context).is_pending());
    armed_rx.recv_timeout(SIGNAL_WAIT).unwrap();
    drop(send);
    assert!(server.join().unwrap(), "cancellation reaches below the TLS read loop");
}

#[test]
fn a_successfully_consumed_body_can_drain_and_return_its_connection_to_the_pool() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/drain", listener.local_addr().unwrap());
    let (release, release_rx) = mpsc::channel();
    let finished = Arc::new(AtomicBool::new(false));
    let fixture_finished = Arc::clone(&finished);
    let server = std::thread::spawn(move || {
        let started = Instant::now();
        let (mut first, _) = loop {
            match listener.accept() {
                Ok(connection) => break connection,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(started.elapsed() < SIGNAL_WAIT);
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("{error}"),
            }
        };
        read_request_head(&mut first);
        first
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx")
            .unwrap();
        release_rx.recv_timeout(SIGNAL_WAIT).unwrap();
        first.write_all(b"y").unwrap();
        let first_worker = std::thread::spawn(move || {
            read_request_head(&mut first);
            first
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nreused")
                .unwrap();
        });
        let mut other_workers = Vec::new();
        while !fixture_finished.load(Ordering::Acquire) && started.elapsed() < SIGNAL_WAIT {
            match listener.accept() {
                Ok((mut other, _)) => other_workers.push(std::thread::spawn(move || {
                    read_request_head(&mut other);
                    other
                        .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 5\r\n\r\nother")
                        .unwrap();
                })),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("{error}"),
            }
        }
        first_worker.join().unwrap();
        for worker in other_workers {
            worker.join().unwrap();
        }
    });
    let transport = NativeHttpTransport::with_pool(Arc::new(HttpPool::new()));
    let completion = ResponseCompletion::default();
    let mut body = block_on(transport.send_with_completion(HttpRequest::get(&url), completion.clone()))
        .unwrap()
        .body;
    assert_eq!(block_on(body.next()).unwrap().unwrap(), b"x"[..]);
    completion.succeed();
    drop(body);
    release.send(()).unwrap();
    let started = Instant::now();
    let reused = loop {
        let response = block_on(transport.send(HttpRequest::get(&url))).unwrap();
        if collect_body(response.body).unwrap() == b"reused" {
            break true;
        }
        if started.elapsed() >= SIGNAL_WAIT {
            break false;
        }
    };
    finished.store(true, Ordering::Release);
    server.join().unwrap();
    assert!(
        reused,
        "the successful request's completed drain permits same-socket reuse"
    );
}
