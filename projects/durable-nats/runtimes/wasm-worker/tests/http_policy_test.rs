use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use durable_nats_wasm_worker::{
    Body, ByteLimit, HostRule, HttpClient, HttpDenial, HttpError, HttpMethod, HttpPolicy,
    HttpRequest, HttpUrl, ReqwestClient,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn serve(reply: Vec<u8>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            counter.fetch_add(1, Ordering::SeqCst);
            let reply = reply.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let mut read = 0;
                loop {
                    let n = socket.read(&mut buf[read..]).await.unwrap_or(0);
                    read += n;
                    if n == 0 || buf[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                socket.write_all(&reply).await.ok();
                socket.shutdown().await.ok();
            });
        }
    });
    (format!("127.0.0.1:{}", addr.port()), hits)
}

fn ok(body: &[u8]) -> Vec<u8> {
    let mut reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    reply.extend_from_slice(body);
    reply
}

fn get(url: &str) -> HttpRequest {
    HttpRequest {
        method: HttpMethod::new("GET"),
        url: HttpUrl::new(url),
        body: Body::default(),
    }
}

fn local(authority: &str) -> HostRule {
    HostRule::parse(authority)
        .unwrap()
        .including_private_addresses()
}

fn client(policy: HttpPolicy) -> ReqwestClient {
    ReqwestClient::new(Duration::from_secs(5), policy)
}

#[tokio::test]
async fn a_client_without_rules_denies_every_host() {
    let (authority, hits) = serve(ok(b"hello")).await;
    let result = client(HttpPolicy::default())
        .send(&get(&format!("http://{authority}/")))
        .await;
    assert_eq!(result, Err(HttpError::Denied(HttpDenial::HostNotAllowed)));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_host_off_the_allowlist_is_denied_before_any_lookup() {
    let policy = HttpPolicy::default().allow(HostRule::parse("api.example.test").unwrap());
    let result = client(policy)
        .send(&get("http://other.example.test/"))
        .await;
    assert_eq!(result, Err(HttpDenial::HostNotAllowed.into()));
}

#[tokio::test]
async fn a_wildcard_rule_admits_subdomains_but_not_the_apex_or_lookalikes() {
    let rule = HostRule::parse("*.example.test").unwrap();
    let policy = HttpPolicy::default().allow(rule);
    let denied = |url: &'static str| {
        let c = client(policy.clone());
        async move { c.send(&get(url)).await }
    };
    for url in [
        "http://example.test/",
        "http://badexample.test/",
        "http://example.test.evil.test/",
    ] {
        assert_eq!(
            denied(url).await,
            Err(HttpDenial::HostNotAllowed.into()),
            "{url}"
        );
    }
}

#[tokio::test]
async fn a_rule_with_a_port_admits_only_that_port() {
    let (authority, hits) = serve(ok(b"hello")).await;
    let port: u16 = authority.rsplit(':').next().unwrap().parse().unwrap();
    let wrong = format!("127.0.0.1:{}", port.wrapping_add(1).max(1));
    let policy = HttpPolicy::default().allow(local(&wrong));
    let result = client(policy)
        .send(&get(&format!("http://{authority}/")))
        .await;
    assert_eq!(result, Err(HttpDenial::HostNotAllowed.into()));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_allowed_loopback_literal_is_still_denied_without_the_private_opt_in() {
    let (authority, hits) = serve(ok(b"hello")).await;
    let policy = HttpPolicy::default().allow(HostRule::parse(&authority).unwrap());
    let result = client(policy)
        .send(&get(&format!("http://{authority}/")))
        .await;
    assert_eq!(result, Err(HttpDenial::AddressNotAllowed.into()));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_name_that_resolves_to_loopback_is_denied_after_resolution() {
    let (authority, hits) = serve(ok(b"hello")).await;
    let port = authority.rsplit(':').next().unwrap();
    let policy = HttpPolicy::default().allow(HostRule::parse("localhost").unwrap());
    let result = client(policy)
        .send(&get(&format!("http://localhost:{port}/")))
        .await;
    assert_eq!(result, Err(HttpDenial::AddressNotAllowed.into()));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn private_link_local_metadata_and_mapped_literals_are_denied() {
    let policy = HttpPolicy::default()
        .allow(HostRule::parse("10.0.0.1").unwrap())
        .allow(HostRule::parse("192.168.1.1").unwrap())
        .allow(HostRule::parse("169.254.169.254").unwrap())
        .allow(HostRule::parse("0.0.0.0").unwrap())
        .allow(HostRule::parse("224.0.0.1").unwrap())
        .allow(HostRule::parse("[::1]").unwrap())
        .allow(HostRule::parse("[fd00:ec2::254]").unwrap())
        .allow(HostRule::parse("[fe80::1]").unwrap())
        .allow(HostRule::parse("[::ffff:127.0.0.1]").unwrap())
        .allow(HostRule::parse("[64:ff9b::a9fe:a9fe]").unwrap());
    let c = client(policy);
    for host in [
        "10.0.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "0.0.0.0",
        "224.0.0.1",
        "[::1]",
        "[fd00:ec2::254]",
        "[fe80::1]",
        "[::ffff:127.0.0.1]",
        "[64:ff9b::a9fe:a9fe]",
    ] {
        assert_eq!(
            c.send(&get(&format!("http://{host}/latest/meta-data/")))
                .await,
            Err(HttpDenial::AddressNotAllowed.into()),
            "{host}"
        );
    }
}

#[tokio::test]
async fn the_private_opt_in_reaches_a_local_listener() {
    let (authority, hits) = serve(ok(b"hello")).await;
    let policy = HttpPolicy::default().allow(local(&authority));
    let response = client(policy)
        .send(&get(&format!("http://{authority}/")))
        .await
        .unwrap();
    assert_eq!(response.status.get(), 200);
    assert_eq!(response.body.as_bytes(), b"hello");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_scheme_other_than_http_is_denied() {
    let policy = HttpPolicy::default().allow(HostRule::parse("example.test").unwrap());
    let result = client(policy).send(&get("ftp://example.test/")).await;
    assert_eq!(result, Err(HttpDenial::UnsupportedScheme.into()));
}

#[tokio::test]
async fn a_declared_oversize_response_is_denied() {
    let (authority, _) = serve(ok(&vec![b'x'; 2048])).await;
    let policy = HttpPolicy::default()
        .allow(local(&authority))
        .response_cap(ByteLimit::new(1024));
    let result = client(policy)
        .send(&get(&format!("http://{authority}/")))
        .await;
    assert_eq!(result, Err(HttpDenial::ResponseTooLarge.into()));
}

#[tokio::test]
async fn an_undeclared_oversize_response_is_cut_off_while_streaming() {
    let mut reply = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
    reply.extend(std::iter::repeat_n(b'x', 8 * 1024 * 1024));
    let (authority, _) = serve(reply).await;
    let policy = HttpPolicy::default()
        .allow(local(&authority))
        .response_cap(ByteLimit::new(1024));
    let result = client(policy)
        .send(&get(&format!("http://{authority}/")))
        .await;
    assert_eq!(result, Err(HttpDenial::ResponseTooLarge.into()));
}

#[tokio::test]
async fn a_response_exactly_at_the_cap_is_returned() {
    let (authority, _) = serve(ok(&vec![b'x'; 1024])).await;
    let policy = HttpPolicy::default()
        .allow(local(&authority))
        .response_cap(ByteLimit::new(1024));
    let response = client(policy)
        .send(&get(&format!("http://{authority}/")))
        .await
        .unwrap();
    assert_eq!(response.body.as_bytes().len(), 1024);
}

#[tokio::test]
async fn a_redirect_is_returned_as_data_and_never_followed() {
    let (target, target_hits) = serve(ok(b"secret")).await;
    let reply = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{target}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let (origin, origin_hits) = serve(reply.into_bytes()).await;
    let policy = HttpPolicy::default()
        .allow(local(&origin))
        .allow(local(&target));
    let response = client(policy)
        .send(&get(&format!("http://{origin}/")))
        .await
        .unwrap();
    assert_eq!(response.status.get(), 302);
    assert_eq!(origin_hits.load(Ordering::SeqCst), 1);
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);
}

#[test]
fn malformed_rules_are_rejected() {
    for rule in ["", "*.", "*.10.0.0.1", "a/b", "user@host", "ho*st"] {
        assert!(HostRule::parse(rule).is_err(), "{rule:?}");
    }
}
