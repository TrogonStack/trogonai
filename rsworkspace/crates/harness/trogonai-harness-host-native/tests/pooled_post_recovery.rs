//! Loopback acceptance for pooled POST reuse and ambiguous delivery.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::future::Future;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use futures_executor::block_on;
use futures_util::StreamExt;
use trogonai_harness_host::{HttpError, HttpRequest, HttpTransport, ResponseBody};
use trogonai_harness_host_native::{http::NativeHttpTransport, http_pool::HttpPool};

const WAIT: Duration = Duration::from_secs(5);
/// `/proc/net/tcp` state of a socket that has received its peer's FIN.
const CLOSE_WAIT: &str = "08";

fn fixture(timeout: Duration) -> (TcpListener, NativeHttpTransport, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/effect", listener.local_addr().unwrap());
    let transport = NativeHttpTransport::pooled_with_timeout(Arc::new(HttpPool::new()), timeout);
    (listener, transport, url)
}

fn accept(listener: &TcpListener) -> TcpStream {
    let start = Instant::now();
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(WAIT)).unwrap();
                stream.set_write_timeout(Some(WAIT)).unwrap();
                return stream;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(start.elapsed() < WAIT, "accept guard expired");
                thread::yield_now();
            }
            Err(e) => panic!("{e}"),
        }
    }
}

/// Blocks until the client end of a connection has taken in the server's FIN.
///
/// `shutdown` returns once the FIN is queued, not once the peer socket has
/// processed it: loopback delivery runs in a softirq that a loaded host can
/// defer. A pooled connection is probed for liveness at checkout, so a POST
/// sent before the FIN lands is written into a socket the server has already
/// closed and is answered with a reset. The test is about the transport
/// reacting to a FIN it has been given, so it waits for the client socket to
/// reach CLOSE_WAIT first.
fn wait_for_client_to_see_fin(client: SocketAddr, server: SocketAddr) {
    let (SocketAddr::V4(client), SocketAddr::V4(server)) = (client, server) else {
        thread::sleep(Duration::from_millis(250));
        return;
    };
    let start = Instant::now();
    loop {
        let Ok(table) = std::fs::read_to_string("/proc/net/tcp") else {
            // No socket table to read; a fixed grace is the best available.
            thread::sleep(Duration::from_millis(250));
            return;
        };
        let state = socket_state(&table, client, server);
        if state == Some(CLOSE_WAIT) {
            return;
        }
        assert!(
            start.elapsed() < WAIT,
            "the client {client} never saw the FIN from {server}: {state:?}"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

/// The state column of the socket whose local end is `local` and remote end is `remote`.
///
/// Both ends have to match: Linux lets connections to different destinations share a local address and port.
fn socket_state(table: &str, local: SocketAddrV4, remote: SocketAddrV4) -> Option<&str> {
    // The kernel prints the address as its in-memory u32 in host byte order, so 127.0.0.1 reads 0100007F on
    // a little-endian host. Reading the octets in native order reproduces that on any host.
    let entry = |address: SocketAddrV4| {
        format!(
            "{:08X}:{:04X}",
            u32::from_ne_bytes(address.ip().octets()),
            address.port()
        )
    };
    let (local, remote) = (entry(local), entry(remote));
    table.lines().skip(1).find_map(|line| {
        let mut fields = line.split_whitespace().skip(1);
        let (local_address, remote_address, state) = (fields.next()?, fields.next()?, fields.next()?);
        if remote_address != remote {
            return None;
        }
        (local_address == local).then_some(state)
    })
}

fn record_post(stream: &mut TcpStream) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
        assert!(head.len() < 8192);
    }
    let head = String::from_utf8(head).unwrap();
    assert!(head.starts_with("POST /effect HTTP/1.1\r\n"));
    let length: usize = head
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().unwrap())
        })
        .unwrap();
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    assert_eq!(body, b"{\"effect\":1}");
}

fn reply(stream: &mut TcpStream) {
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
        .unwrap();
}

fn collect(mut body: ResponseBody) -> Result<Vec<u8>, HttpError> {
    block_on(async {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            bytes.extend_from_slice(&chunk?);
        }
        Ok(bytes)
    })
}

fn post(url: &str) -> HttpRequest {
    HttpRequest::post_json(url, "{\"effect\":1}")
}

fn ambiguous(error: HttpError) {
    assert!(
        matches!(
            error,
            HttpError::Transport {
                possibly_delivered: true,
                ..
            }
        ),
        "{error:?}"
    );
}

/// Two connections share one local address and port. Only the first gets a FIN, so a lookup that ignored the
/// remote end would give both the same answer, and one of the two checks would fail whichever row comes first.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn fin_wait_tells_apart_connections_that_share_a_local_port() {
    async fn connect(local: SocketAddr, listener: &TcpListener) -> tokio::net::TcpStream {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_reuseaddr(true).unwrap();
        socket.bind(local).unwrap();
        socket.connect(listener.local_addr().unwrap()).await.unwrap()
    }

    let closing_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let open_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let closing_client = connect("127.0.0.1:0".parse().unwrap(), &closing_listener).await;
    let shared = closing_client.local_addr().unwrap();
    let open_client = connect(shared, &open_listener).await;
    assert_eq!(open_client.local_addr().unwrap(), shared);
    let closing = accept(&closing_listener);
    let _open = accept(&open_listener);

    closing.shutdown(Shutdown::Both).unwrap();
    wait_for_client_to_see_fin(shared, closing_listener.local_addr().unwrap());

    let (SocketAddr::V4(local), SocketAddr::V4(remote)) = (shared, open_listener.local_addr().unwrap()) else {
        panic!("both ends are IPv4");
    };
    let table = std::fs::read_to_string("/proc/net/tcp").unwrap();
    assert_ne!(socket_state(&table, local, remote), Some(CLOSE_WAIT));
}

#[test]
fn healthy_reuse_then_idle_fin_recovers_without_duplicate_posts() {
    let (listener, transport, url) = fixture(WAIT);
    let (close, close_rx) = mpsc::channel();
    let (closed, closed_rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let mut first = accept(&listener);
        let mut effects = 0;
        for _ in 0..2 {
            record_post(&mut first);
            effects += 1;
            reply(&mut first);
        }
        close_rx.recv_timeout(WAIT).unwrap();
        let (client, server) = (first.peer_addr().unwrap(), first.local_addr().unwrap());
        first.shutdown(Shutdown::Both).unwrap();
        drop(first);
        wait_for_client_to_see_fin(client, server);
        closed.send(()).unwrap();
        let mut second = accept(&listener);
        record_post(&mut second);
        effects += 1;
        reply(&mut second);
        (2, effects)
    });
    for _ in 0..2 {
        assert_eq!(
            collect(block_on(transport.send(post(&url))).unwrap().body).unwrap(),
            b"ok"
        );
    }
    close.send(()).unwrap();
    // Longer than the server's own guard, so a FIN that never lands fails there, with the socket state.
    closed_rx.recv_timeout(WAIT * 2).unwrap();
    assert_eq!(
        collect(block_on(transport.send(post(&url))).unwrap().body).unwrap(),
        b"ok"
    );
    assert_eq!(server.join().unwrap(), (2, 3));
    eprintln!("healthy + idle FIN: accepted connections=2 recorded POST effects=3");
}

#[test]
fn executed_posts_with_missing_or_partial_responses_are_never_replayed() {
    for warm in [false, true] {
        for response in [
            b"".as_slice(),
            b"HTTP/1.1 200",
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nx",
        ] {
            let (listener, transport, url) = fixture(WAIT);
            let (done, done_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut stream = accept(&listener);
                if warm {
                    record_post(&mut stream);
                    reply(&mut stream);
                }
                record_post(&mut stream);
                stream.write_all(response).unwrap();
                stream.shutdown(Shutdown::Both).unwrap();
                drop(stream);
                done_rx.recv_timeout(WAIT).unwrap();
                assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
                (1, 1 + usize::from(warm))
            });
            if warm {
                assert_eq!(
                    collect(block_on(transport.send(post(&url))).unwrap().body).unwrap(),
                    b"ok"
                );
            }
            let error = match block_on(transport.send(post(&url))) {
                Ok(response) => collect(response.body).unwrap_err(),
                Err(error) => error,
            };
            ambiguous(error);
            done.send(()).unwrap();
            assert_eq!(server.join().unwrap(), (1, 1 + usize::from(warm)));
            eprintln!(
                "warm={warm} response bytes={}: accepted connections=1 recorded POST effects={}",
                response.len(),
                1 + usize::from(warm)
            );
        }
    }
}

#[test]
fn dropping_send_or_body_cancels_an_executed_post_without_replay() {
    for body_phase in [false, true] {
        let (listener, transport, url) = fixture(WAIT);
        let (recorded, recorded_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            record_post(&mut stream);
            if body_phase {
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx")
                    .unwrap();
            }
            recorded.send(()).unwrap();
            let result = stream.read(&mut [0]);
            assert!(matches!(result, Ok(0)) || result.is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset));
            assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
            (1, 1)
        });
        if body_phase {
            let mut body = block_on(transport.send(post(&url))).unwrap().body;
            assert_eq!(block_on(body.next()).unwrap().unwrap(), b"x"[..]);
            recorded_rx.recv_timeout(WAIT).unwrap();
            drop(body);
        } else {
            let mut send = Box::pin(transport.send(post(&url)));
            let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
            assert!(send.as_mut().poll(&mut context).is_pending());
            recorded_rx.recv_timeout(WAIT).unwrap();
            drop(send);
        }
        assert_eq!(server.join().unwrap(), (1, 1));
        eprintln!("cancel body={body_phase}: accepted connections=1 recorded POST effects=1");
    }
}

#[test]
fn body_deadline_preserves_ambiguity_without_replaying_the_post() {
    let (listener, transport, url) = fixture(Duration::from_millis(500));
    let server = thread::spawn(move || {
        let mut stream = accept(&listener);
        record_post(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx")
            .unwrap();
        assert!(matches!(stream.read(&mut [0]), Ok(0)));
        assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
        (1, 1)
    });
    ambiguous(collect(block_on(transport.send(post(&url))).unwrap().body).unwrap_err());
    assert_eq!(server.join().unwrap(), (1, 1));
    eprintln!("deadline: accepted connections=1 recorded POST effects=1");
}
