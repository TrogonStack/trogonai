use std::thread;

use futures_executor::block_on;

use super::*;

/// Opens a socket and has a thread fetch `request` from it.
fn exchange(request: &'static str) -> (Result<String, LoopbackError>, String) {
    let socket = block_on(NativeLoopback.open("/callback", "done")).expect("a socket");
    let port = socket.port();
    let browser = thread::spawn(move || {
        let mut stream = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).expect("connect");
        stream.write_all(request.as_bytes()).expect("write");
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    });
    let caught = block_on(socket.catch(Duration::from_secs(5), &CancelToken::default()));
    let answer = browser.join().expect("the browser thread");
    (caught, answer)
}

#[test]
fn a_redirect_arriving_on_the_socket_is_handed_back_whole() {
    let (caught, answer) = exchange("GET /callback?code=abc&state=xyz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(caught.expect("the redirect"), "/callback?code=abc&state=xyz");
    assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(answer.ends_with("\r\n\r\ndone"));
    assert!(answer.contains("Content-Length: 4\r\n"));
}

#[test]
fn a_request_for_somewhere_else_is_refused_and_waited_past() {
    let (caught, answer) = exchange("GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(
        caught.err(),
        Some(LoopbackError::TimedOut),
        "the wait has to outlive a request for something else, not end on it"
    );
    assert!(answer.starts_with("HTTP/1.1 404 Not Found\r\n"), "{answer}");
}

#[test]
fn a_post_is_not_a_browser_following_a_redirect() {
    let (caught, answer) = exchange("POST /callback?code=abc HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(caught.err(), Some(LoopbackError::TimedOut));
    assert!(answer.starts_with("HTTP/1.1 404 Not Found\r\n"), "{answer}");
}

/// A browser opens a connection before it has anything to send and closes
/// it again. Ending the wait there loses the redirect that follows, which
/// is what `trogonai-agent login grok` did: the speculative connection arrived first
/// and the login reported `failed to sign in` while the browser was still
/// on the authorization page.
#[test]
fn a_speculative_connection_does_not_lose_the_redirect_behind_it() {
    let socket = block_on(NativeLoopback.open("/callback", "done")).expect("a socket");
    let port = socket.port();
    let browser = thread::spawn(move || {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        drop(TcpStream::connect(address).expect("the speculative connection"));
        let mut stream = TcpStream::connect(address).expect("the redirect");
        stream
            .write_all(b"GET /callback?code=abc&state=xyz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .expect("write");
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    });

    let caught = block_on(socket.catch(Duration::from_secs(5), &CancelToken::default()));
    let answer = browser.join().expect("the browser thread");

    assert_eq!(caught.expect("the redirect"), "/callback?code=abc&state=xyz");
    assert!(answer.ends_with("\r\n\r\ndone"), "{answer}");
}

fn send(port: u16, request: &'static str) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut stream = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).expect("connect");
        stream.write_all(request.as_bytes()).expect("write");
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    })
}

#[test]
fn a_return_with_another_sign_ins_state_is_refused_and_waited_past() {
    let socket = block_on(NativeLoopback.open("/callback", "done")).expect("a socket");
    socket.expect_state("mine");
    let port = socket.port();
    let stray = send(
        port,
        "GET /callback?code=c0&state=other HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    let own = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        send(
            port,
            "GET /callback?code=c1&state=mine HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .join()
        .expect("own")
    });
    let caught = block_on(socket.catch(Duration::from_secs(5), &CancelToken::default()));
    assert_eq!(caught.expect("the redirect"), "/callback?code=c1&state=mine");
    let stray = stray.join().expect("stray");
    assert!(stray.starts_with("HTTP/1.1 404 Not Found\r\n"), "{stray}");
    assert!(own.join().expect("own").ends_with("\r\n\r\ndone"));
}

#[test]
fn a_return_without_a_state_is_refused_once_one_is_expected() {
    let socket = block_on(NativeLoopback.open("/callback", "done")).expect("a socket");
    socket.expect_state("mine");
    let stray = send(
        socket.port(),
        "GET /callback?code=c0 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    let caught = block_on(socket.catch(Duration::from_millis(600), &CancelToken::default()));
    assert_eq!(caught.err(), Some(LoopbackError::TimedOut));
    assert!(stray.join().expect("stray").starts_with("HTTP/1.1 404 Not Found\r\n"));
}

#[test]
fn a_silent_connection_neither_fails_the_wait_nor_hides_the_redirect() {
    let socket = block_on(NativeLoopback.open("/callback", "done")).expect("a socket");
    socket.expect_state("mine");
    let port = socket.port();
    let silent = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).expect("the silent connection");
    let own = send(
        port,
        "GET /callback?code=c1&state=mine HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    let started = std::time::Instant::now();
    let caught = block_on(socket.catch(Duration::from_secs(5), &CancelToken::default()));
    assert_eq!(caught.expect("the redirect"), "/callback?code=c1&state=mine");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    assert!(own.join().expect("own").ends_with("\r\n\r\ndone"));
    drop(silent);
}

#[test]
fn a_silent_connection_alone_runs_the_budget_out() {
    let socket = block_on(NativeLoopback.open("/callback", "done")).expect("a socket");
    let silent =
        TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, socket.port()))).expect("the silent connection");
    let caught = block_on(socket.catch(Duration::from_millis(800), &CancelToken::default()));
    assert_eq!(caught.err(), Some(LoopbackError::TimedOut));
    drop(silent);
}

#[test]
fn a_wait_nobody_is_waiting_for_ends_at_once() {
    let socket = block_on(NativeLoopback.open("/callback", "done")).expect("a socket");
    let cancel = CancelToken::default();
    cancel.cancel();
    let caught = block_on(socket.catch(Duration::from_secs(60), &cancel));
    assert_eq!(caught.err(), Some(LoopbackError::Cancelled));
}

#[test]
fn a_browser_that_never_arrives_runs_the_budget_out() {
    let socket = block_on(NativeLoopback.open("/callback", "done")).expect("a socket");
    let caught = block_on(socket.catch(Duration::from_millis(10), &CancelToken::default()));
    assert_eq!(caught.err(), Some(LoopbackError::TimedOut));
}

#[test]
fn a_pinned_port_already_in_use_is_named() {
    let holder = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).expect("a held port");
    let port = holder.local_addr().expect("local addr").port();
    let error = block_on(NativeLoopback.open_at(Some(port), "/callback", "done"))
        .err()
        .expect("the port is taken");
    let LoopbackError::NotOpened(said) = error else {
        panic!("the port is taken, so the socket is not opened: {error:?}");
    };
    assert!(said.contains(&port.to_string()), "{said}");
    assert!(said.contains("in use"), "{said}");
}

#[test]
fn every_socket_is_bound_somewhere_of_its_own() {
    let first = block_on(NativeLoopback.open("/callback", "done")).expect("a socket");
    let second = block_on(NativeLoopback.open("/callback", "done")).expect("a socket");
    assert_ne!(first.port(), 0);
    assert_ne!(first.port(), second.port());
}

/// How many ephemeral ports setup may release before the pinned bind.
///
/// The product has to bind the port itself, so the probe cannot stay open.
/// Another socket can take a just-released port. Only the public "in use"
/// error spends a candidate. Any other open error, and running out of
/// candidates, still fail. This is not a retry of the redirect assertions.
const PINNED_SETUP_CANDIDATES: u8 = 8;

fn open_pinned_ipv6_socket(mut before_pinned_bind: impl FnMut(TcpListener)) -> (u16, Box<dyn Loopback>) {
    let mut rejected = None;
    for _ in 0..PINNED_SETUP_CANDIDATES {
        let probe = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).expect("a probe port");
        let port = probe.local_addr().expect("local addr").port();
        before_pinned_bind(probe);
        match block_on(NativeLoopback.open_at(Some(port), "/callback", "done")) {
            Ok(socket) => return (port, socket),
            Err(LoopbackError::NotOpened(said)) if said.contains("in use") => rejected = Some(said),
            Err(error) => {
                panic!("pinned setup failed for a reason other than the port being taken: {error}")
            }
        }
    }
    panic!("pinned setup exhausted {PINNED_SETUP_CANDIDATES} address-in-use candidates: {rejected:?}")
}

/// A pinned port is registered with the OAuth provider ahead of time, so a
/// browser redirecting to `::1` on that port (which is what some stacks
/// prefer over `127.0.0.1`) has to be caught too, not just one that
/// redirects to the IPv4 loopback.
#[test]
fn a_pinned_port_also_catches_a_redirect_arriving_over_ipv6() {
    let (port, socket) = open_pinned_ipv6_socket(|_| {});
    assert_eq!(socket.port(), port);

    let browser = thread::spawn(move || {
        let mut stream = TcpStream::connect(SocketAddr::from((Ipv6Addr::LOCALHOST, port))).expect("connect over ipv6");
        stream
            .write_all(b"GET /callback?code=abc&state=xyz HTTP/1.1\r\nHost: [::1]\r\n\r\n")
            .expect("write");
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    });

    let caught = block_on(socket.catch(Duration::from_secs(5), &CancelToken::default()));
    let answer = browser.join().expect("the browser thread");

    assert_eq!(caught.expect("the redirect"), "/callback?code=abc&state=xyz");
    assert!(answer.ends_with("\r\n\r\ndone"), "{answer}");
}

/// The probe has to be dropped before the product can bind that port, and
/// another socket can take it in between. Setup has to end holding a
/// different pinned port, not fail the redirect assertions.
#[test]
fn a_probe_port_stolen_before_the_pinned_bind_still_opens_ipv6() {
    let mut stolen = None;
    let (port, socket) = open_pinned_ipv6_socket(|probe| {
        if stolen.is_none() {
            stolen = Some(probe);
        }
    });
    let stolen = stolen.expect("the first candidate was released");
    let stolen_port = stolen.local_addr().expect("stolen addr").port();
    assert_ne!(port, stolen_port);
    assert_eq!(socket.port(), port);
    let connected = TcpStream::connect(SocketAddr::from((Ipv6Addr::LOCALHOST, socket.port())));
    assert!(connected.is_ok(), "the replacement pinned port accepts ipv6");
    drop(stolen);
}

/// An ephemeral port is never registered with anything ahead of time, so
/// there is nothing for a browser to redirect to over IPv6 at that
/// address, and binding a second listener there would be wasted work.
#[test]
fn an_ephemeral_port_does_not_bind_an_ipv6_listener() {
    let socket = block_on(NativeLoopback.open("/callback", "done")).expect("a socket");
    let port = socket.port();
    assert!(
        TcpStream::connect(SocketAddr::from((Ipv6Addr::LOCALHOST, port))).is_err(),
        "nothing should be listening on the ipv6 loopback for an ephemeral port"
    );
}
