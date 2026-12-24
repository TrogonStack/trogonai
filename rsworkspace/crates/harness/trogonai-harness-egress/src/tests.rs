use std::io::Cursor;
use std::sync::mpsc::Receiver;

use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject as _};
use serde_json::json;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

use super::*;

fn policy(mode: &str, origin: &str) -> String {
    json!({
        "mode": mode,
        "rules": [{"origin": origin, "methods": ["GET", "POST"], "path_prefix": "/v1/"}],
        "secrets": [{"placeholder": "{{TROGONAI_SECRET_TOKEN}}", "env": "TEST_TOKEN", "origin": origin, "methods": ["POST"], "path_prefix": "/v1/allowed"}]
    }).to_string()
}

fn config(mode: &str, origin: &str) -> EgressConfig {
    EgressConfig::from_json(&policy(mode, origin), |_| Some("host-only-test-value".into())).unwrap()
}

#[test]
fn secrets_require_exact_origin_method_and_path_even_in_warning_mode() {
    let config = config("warn", "https://api.example");
    let marker = b"Bearer {{TROGONAI_SECRET_TOKEN}}";
    for (url, method) in [
        ("https://api.example/v1/other", "POST"),
        ("https://api.example/v1/allowed-suffix", "POST"),
        ("https://api.example/v1/allowed", "GET"),
        ("https://other.example/v1/allowed", "POST"),
        ("https://api.example:444/v1/allowed", "POST"),
    ] {
        let target = Target::parse(url).unwrap();
        assert!(matches!(
            config.substitute(&target, method, marker),
            Err(EgressError::SecretScope)
        ));
    }
    let target = Target::parse("https://api.example/v1/allowed").unwrap();
    assert_eq!(
        config.substitute(&target, "POST", marker).unwrap(),
        b"Bearer host-only-test-value"
    );
    for unknown in [b"{{TROGONAI_SECRET_UNKNOWN}}".as_slice(), b"{{TROGONAI_SECRET_TOKEN"] {
        assert!(matches!(
            config.substitute(&target, "POST", unknown),
            Err(EgressError::SecretScope)
        ));
    }
}

#[test]
fn rule_path_boundaries_and_ambiguous_paths_cannot_bypass_admission() {
    let config = config("enforce", "https://api.example");
    for path in ["/v11/resource", "/", "/other"] {
        assert!(matches!(
            config.authorize(&Target::parse(&format!("https://api.example{path}")).unwrap(), "GET"),
            Err(EgressError::Denied)
        ));
    }
    for path in [
        "/v1/../secret",
        "/v1/%2e%2e/secret",
        "/v1/%252e/secret",
        "/v1/%2fsecret",
        "/v1/\\secret",
    ] {
        assert!(Target::parse(&format!("https://api.example{path}")).is_err());
    }
    assert!(
        config
            .authorize(&Target::parse("https://api.example/v1/resource").unwrap(), "GET")
            .is_ok()
    );
}

#[test]
fn every_resolved_address_must_be_public_including_metadata_and_mapped_ipv4() {
    let public = "93.184.216.34:443".parse().unwrap();
    assert!(upstream::validate_addresses(&[public]).is_ok());
    for address in [
        "169.254.169.254:443",
        "100.100.100.200:443",
        "127.0.0.1:443",
        "10.0.0.1:443",
        "[::ffff:169.254.169.254]:443",
        "[fd00:ec2::254]:443",
    ] {
        assert!(upstream::validate_addresses(&[public, address.parse().unwrap()]).is_err());
    }
    assert!(upstream::validate_addresses(&[]).is_err());
}

#[test]
fn missing_secrets_and_unknown_policy_fields_are_rejected_before_listening() {
    assert!(EgressConfig::from_json(&policy("enforce", "https://api.example"), |_| None).is_err());
    for value in ["", "header\r\ninjection", "invalid\0value"] {
        assert!(EgressConfig::from_json(&policy("enforce", "https://api.example"), |_| Some(value.into())).is_err());
    }
    assert!(EgressConfig::from_json(r#"{"mode":"warn","rules":[],"allow_private":true}"#, |_| { None }).is_err());
}

#[test]
fn http_smuggling_and_oversize_inputs_are_rejected() {
    for input in [
        "POST / HTTP/1.1\r\nHost: api.example\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n",
        "POST / HTTP/1.1\r\nHost: api.example\r\nTransfer-Encoding: chunked\r\nContent-Length: 0\r\n\r\n",
        "POST / HTTP/1.1\r\nHost: api.example\r\nContent-Length: 1048577\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: api.example\r\nUpgrade: websocket\r\n\r\n",
    ] {
        assert!(http::read_request(&mut Cursor::new(input)).is_err());
    }
    assert!(http::read_request(&mut Cursor::new(vec![b'x'; crate::constants::MAX_HEADER_BYTES + 1])).is_err());
}

fn raw_request(proxy: &EgressProxy, bytes: &[u8]) -> String {
    let mut socket = TcpStream::connect(proxy.local_addr()).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    socket.write_all(proxy.connection_token()).unwrap();
    socket.write_all(bytes).unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn the_live_loopback_listener_denies_metadata_even_in_warning_mode() {
    let proxy = EgressProxy::start(config("warn", "https://api.example"), None).unwrap();
    assert!(proxy.local_addr().ip().is_loopback());
    assert!(proxy.ca_pem().contains("BEGIN CERTIFICATE"));
    assert!(!proxy.ca_pem().contains("PRIVATE KEY"));
    for authority in [
        "169.254.169.254:443",
        "100.100.100.200:443",
        "[::ffff:169.254.169.254]:443",
    ] {
        let response = raw_request(
            &proxy,
            format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes(),
        );
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    }
}

#[derive(Debug)]
struct LocalTestResolver(SocketAddr);

impl Resolver for LocalTestResolver {
    fn resolve(
        &self,
        _: &ureq::http::Uri,
        _: &ureq::config::Config,
        _: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let mut addresses = self.empty();
        addresses.push(self.0);
        Ok(addresses)
    }
}

fn upstream_fixture() -> (String, Upstream, JoinHandle<http::Request>) {
    upstream_fixture_response(http::Response {
        status: 200,
        headers: BTreeMap::from([("content-type".into(), "text/plain".into())]),
        body: b"upstream saw host-only-test-value".to_vec(),
    })
}

fn upstream_fixture_response(response: http::Response) -> (String, Upstream, JoinHandle<http::Request>) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let ca = CertificateAuthority::new().unwrap();
    let server_config = ca.server_config("api.example").unwrap();
    let cert = ureq::tls::Certificate::from_pem(ca.pem().as_bytes()).unwrap();
    let tls_config = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::Specific(Arc::new(vec![cert])))
        .build();
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .tls_config(tls_config)
        .timeout_global(Some(Duration::from_secs(5)))
        .build();
    let upstream = Upstream::with_agent(ureq::Agent::with_parts(
        config,
        DefaultConnector::default(),
        LocalTestResolver(address),
    ));
    let task = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut tls = rustls::StreamOwned::new(rustls::ServerConnection::new(server_config).unwrap(), socket);
        let request = http::read_request(&mut tls).unwrap();
        let _ = http::write_response(&mut tls, response);
        tls.conn.send_close_notify();
        let _ = tls.flush();
        request
    });
    (format!("https://api.example:{}", address.port()), upstream, task)
}

fn tls_request(proxy: &EgressProxy, authority: &str, request: &[u8]) -> String {
    let mut socket = TcpStream::connect(proxy.local_addr()).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    socket.write_all(proxy.connection_token()).unwrap();
    socket
        .write_all(format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes())
        .unwrap();
    let mut response = Vec::new();
    while !response.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        response.push(byte[0]);
    }
    assert!(response.starts_with(b"HTTP/1.1 200"));
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(proxy.ca_pem().as_bytes()).unwrap())
        .unwrap();
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut tls = rustls::StreamOwned::new(
        rustls::ClientConnection::new(Arc::new(config), ServerName::try_from("api.example").unwrap()).unwrap(),
        socket,
    );
    tls.write_all(request).unwrap();
    tls.flush().unwrap();
    let mut response = String::new();
    tls.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn real_connect_tls_and_upstream_tls_keep_injected_credentials_on_the_host() {
    let (origin, upstream, task) = upstream_fixture();
    let proxy = EgressProxy::start_with_upstream(config("enforce", &origin), upstream).unwrap();
    let authority = origin.strip_prefix("https://").unwrap();
    let body = "{\"token\":\"{{TROGONAI_SECRET_TOKEN}}\"}";
    let request = format!(
        "POST /v1/allowed HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {{{{TROGONAI_SECRET_TOKEN}}}}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let response = tls_request(&proxy, authority, request.as_bytes());
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(!response.contains("host-only-test-value"));
    assert!(response.contains("{{TROGONAI_SECRET_TOKEN}}"));
    let received = task.join().unwrap();
    assert_eq!(received.headers["authorization"], "Bearer host-only-test-value");
    assert_eq!(received.body, b"{\"token\":\"host-only-test-value\"}");
}

#[test]
fn guest_tls_negotiates_post_quantum_key_exchange() {
    let authority = CertificateAuthority::new().unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(authority.pem().as_bytes()).unwrap())
        .unwrap();
    // A rustls server takes the first group in the client's order, so the
    // stand-in guest states its own preference.
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(trogon_std::post_quantum_preferred_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut guest =
        rustls::ClientConnection::new(Arc::new(config), ServerName::try_from("api.example").unwrap()).unwrap();
    let mut proxy = rustls::ServerConnection::new(authority.server_config("api.example").unwrap()).unwrap();
    while guest.is_handshaking() {
        let mut to_proxy = Vec::new();
        guest.write_tls(&mut to_proxy).unwrap();
        proxy.read_tls(&mut to_proxy.as_slice()).unwrap();
        proxy.process_new_packets().unwrap();
        let mut to_guest = Vec::new();
        proxy.write_tls(&mut to_guest).unwrap();
        guest.read_tls(&mut to_guest.as_slice()).unwrap();
        guest.process_new_packets().unwrap();
    }
    assert_eq!(
        guest.negotiated_key_exchange_group().unwrap().name(),
        rustls::NamedGroup::X25519MLKEM768
    );
}

#[test]
fn connect_authority_cannot_be_changed_by_the_inner_host_header() {
    let proxy = EgressProxy::start(config("warn", "https://api.example"), None).unwrap();
    let response = tls_request(
        &proxy,
        "api.example:443",
        b"GET /v1/allowed HTTP/1.1\r\nHost: other.example\r\n\r\n",
    );
    assert!(response.starts_with("HTTP/1.1 403"));
    assert_eq!(proxy.warning_count(), 0);
}

#[test]
fn warning_mode_counts_out_of_policy_requests_without_granting_secrets() {
    let (origin, upstream, task) = upstream_fixture();
    let proxy = EgressProxy::start_with_upstream(config("warn", &origin), upstream).unwrap();
    let authority = origin.strip_prefix("https://").unwrap();
    let response = tls_request(
        &proxy,
        authority,
        format!("GET /outside HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes(),
    );
    assert!(response.starts_with("HTTP/1.1 200"));
    assert_eq!(proxy.warning_count(), 1);
    task.join().unwrap();
    let response = tls_request(
        &proxy,
        authority,
        format!("GET /outside HTTP/1.1\r\nHost: {authority}\r\nAuthorization: {{{{TROGONAI_SECRET_TOKEN}}}}\r\n\r\n")
            .as_bytes(),
    );
    assert!(response.starts_with("HTTP/1.1 403"));
}

#[test]
fn dropping_the_proxy_closes_idle_connections_and_releases_its_listener() {
    let proxy = EgressProxy::start(config("enforce", "https://api.example"), None).unwrap();
    let address = proxy.local_addr();
    let mut socket = TcpStream::connect(address).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    socket.write_all(b"GET ").unwrap();
    let started = std::time::Instant::now();
    drop(proxy);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(TcpStream::connect(address).is_err());
    let mut byte = [0];
    assert!(matches!(socket.read(&mut byte), Ok(0) | Err(_)));
}

#[test]
fn a_local_connection_without_the_host_relay_token_is_closed() {
    let proxy = EgressProxy::start(config("warn", "https://api.example"), None).unwrap();
    let mut socket = TcpStream::connect(proxy.local_addr()).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    socket.write_all(&[0; 32]).unwrap();
    let mut byte = [0];
    assert!(matches!(socket.read(&mut byte), Ok(0) | Err(_)));
    assert_eq!(proxy.warning_count(), 0);
}

#[test]
fn the_listener_caps_concurrent_connections_and_cleans_them_up() {
    let proxy = EgressProxy::start(config("enforce", "https://api.example"), None).unwrap();
    let sockets = (0..MAX_CONNECTIONS)
        .map(|_| {
            let mut socket = TcpStream::connect(proxy.local_addr()).unwrap();
            socket.write_all(proxy.connection_token()).unwrap();
            socket
        })
        .collect::<Vec<_>>();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while proxy.connections.lock().unwrap().len() != MAX_CONNECTIONS {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut excess = TcpStream::connect(proxy.local_addr()).unwrap();
    excess.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut byte = [0];
    assert!(matches!(excess.read(&mut byte), Ok(0) | Err(_)));
    assert_eq!(proxy.connections.lock().unwrap().len(), MAX_CONNECTIONS);
    drop(proxy);
    drop(sockets);
}

#[test]
fn upstream_redirects_are_returned_without_following_a_new_destination() {
    let (origin, upstream, task) = upstream_fixture_response(http::Response {
        status: 302,
        headers: BTreeMap::from([("location".into(), "https://169.254.169.254/latest".into())]),
        body: vec![],
    });
    let proxy = EgressProxy::start_with_upstream(config("enforce", &origin), upstream).unwrap();
    let authority = origin.strip_prefix("https://").unwrap();
    let response = tls_request(
        &proxy,
        authority,
        format!("GET /v1/allowed HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes(),
    );
    assert!(response.starts_with("HTTP/1.1 302"), "{response}");
    assert!(response.contains("location: https://169.254.169.254/latest"));
    task.join().unwrap();
}

#[test]
fn upstream_responses_over_the_bound_are_rejected() {
    let (origin, upstream, task) = upstream_fixture_response(http::Response {
        status: 200,
        headers: BTreeMap::new(),
        body: vec![b'x'; MAX_RESPONSE_BYTES + 1],
    });
    let proxy = EgressProxy::start_with_upstream(config("enforce", &origin), upstream).unwrap();
    let authority = origin.strip_prefix("https://").unwrap();
    let response = tls_request(
        &proxy,
        authority,
        format!("GET /v1/allowed HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes(),
    );
    assert!(response.starts_with("HTTP/1.1 413"), "{response}");
    task.join().unwrap();
}

/// A loopback HTTPS upstream for `api.example` whose certificate chains to a CA
/// generated per test, as an inspecting network's would. No public root signs
/// that CA, so an upstream trusting only the bundled roots must refuse it.
struct InspectedUpstream {
    origin: String,
    address: SocketAddr,
    ca: CertificateAuthority,
    answered: Arc<AtomicU64>,
    /// The key exchange group of each connection, in arrival order.
    negotiated: Receiver<Option<rustls::NamedGroup>>,
}

impl InspectedUpstream {
    fn start() -> Self {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let ca = CertificateAuthority::new().unwrap();
        let server_config = ca.server_config("api.example").unwrap();
        let answered = Arc::new(AtomicU64::new(0));
        let counter = answered.clone();
        let (groups, negotiated) = std::sync::mpsc::channel();
        // Detached: it serves until the test process exits.
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let Ok(socket) = socket else { continue };
                let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
                let Ok(connection) = rustls::ServerConnection::new(server_config.clone()) else {
                    continue;
                };
                let mut tls = rustls::StreamOwned::new(connection, socket);
                // A handshake the client refuses surfaces here as a read
                // error, and the request is never answered.
                let request = http::read_request(&mut tls);
                let _ = groups.send(tls.conn.negotiated_key_exchange_group().map(|group| group.name()));
                if request.is_err() {
                    continue;
                }
                let response = http::Response {
                    status: 200,
                    headers: BTreeMap::from([("content-type".into(), "text/plain".into())]),
                    body: b"inspected upstream".to_vec(),
                };
                if http::write_response(&mut tls, response).is_ok() {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                tls.conn.send_close_notify();
                let _ = tls.flush();
            }
        });
        Self {
            origin: format!("https://api.example:{}", address.port()),
            address,
            ca,
            answered,
            negotiated,
        }
    }

    /// An upstream built exactly as production builds it, resolving to this
    /// peer instead of a public address.
    fn upstream(&self, extra_roots: Option<&ExtraTlsRoots>) -> Upstream {
        Upstream::with_resolver(extra_roots, LocalTestResolver(self.address))
    }

    fn roots(&self) -> ExtraTlsRoots {
        ExtraTlsRoots::from_pem(
            std::path::Path::new("/etc/example/proxy-ca.pem"),
            self.ca.pem().as_bytes(),
        )
        .unwrap()
    }

    fn get(&self, upstream: &Upstream) -> Result<http::Response, EgressError> {
        let target = policy::Target::parse(&format!("{}/v1/allowed", self.origin)).unwrap();
        upstream.send(
            &target,
            http::Request {
                method: "GET".into(),
                target: "/v1/allowed".into(),
                headers: BTreeMap::new(),
                body: Vec::new(),
            },
        )
    }

    fn answered(&self) -> u64 {
        self.answered.load(Ordering::SeqCst)
    }
}

#[test]
fn an_upstream_signed_by_an_unknown_ca_is_refused_with_bundled_roots_only() {
    let peer = InspectedUpstream::start();
    let result = peer.get(&peer.upstream(None));
    assert!(matches!(result, Err(EgressError::Upstream)));
    assert_eq!(peer.answered(), 0);
}

#[test]
fn upstream_tls_negotiates_post_quantum_key_exchange() {
    let peer = InspectedUpstream::start();
    let roots = peer.roots();
    // With bundled roots only the upstream refuses this peer's certificate, but
    // after the group is settled, so both configurations are observed.
    for extra_roots in [None, Some(&roots)] {
        let _ = peer.get(&peer.upstream(extra_roots));
        assert_eq!(
            peer.negotiated.recv_timeout(Duration::from_secs(10)).unwrap(),
            Some(rustls::NamedGroup::X25519MLKEM768),
            "extra roots: {}",
            extra_roots.is_some()
        );
    }
}

#[test]
fn extra_roots_admit_an_upstream_signed_by_the_named_ca() {
    let peer = InspectedUpstream::start();
    let roots = peer.roots();
    let response = peer.get(&peer.upstream(Some(&roots))).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"inspected upstream");
    assert_eq!(peer.answered(), 1);
}

#[test]
fn extra_roots_for_another_ca_still_refuse_the_upstream() {
    let peer = InspectedUpstream::start();
    let unrelated = InspectedUpstream::start();
    let roots = unrelated.roots();
    let result = peer.get(&peer.upstream(Some(&roots)));
    assert!(matches!(result, Err(EgressError::Upstream)));
    assert_eq!(peer.answered(), 0);
}

#[test]
fn the_proxy_relays_through_an_upstream_trusted_by_extra_roots() {
    let peer = InspectedUpstream::start();
    let roots = peer.roots();
    let proxy = EgressProxy::start_with_upstream(config("enforce", &peer.origin), peer.upstream(Some(&roots))).unwrap();
    let authority = peer.origin.strip_prefix("https://").unwrap();
    let response = tls_request(
        &proxy,
        authority,
        format!("GET /v1/allowed HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes(),
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("inspected upstream"), "{response}");
    assert_eq!(peer.answered(), 1);
}

#[test]
fn the_proxy_refuses_an_inspected_upstream_without_extra_roots() {
    let peer = InspectedUpstream::start();
    let proxy = EgressProxy::start_with_upstream(config("enforce", &peer.origin), peer.upstream(None)).unwrap();
    let authority = peer.origin.strip_prefix("https://").unwrap();
    let response = tls_request(
        &proxy,
        authority,
        format!("GET /v1/allowed HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes(),
    );
    assert!(!response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(peer.answered(), 0);
}
