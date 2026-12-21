//! Postgres connections, whose TLS upgrade the proxy relays before it decides.

use super::*;

/// Spawns a fake Postgres upstream: reads the 8-byte `SSLRequest`, replies
/// with `reply_byte` (`S`/`N`/etc.), and if `reply_byte == b'S'` also reads
/// whatever ClientHello bytes the negotiation relays before EOF. Returns
/// everything received after the initial `SSLRequest`, so tests can assert
/// that a Deny decision lets nothing past negotiation reach upstream.
pub(super) fn spawn_fake_pg_upstream(
    listener: TcpListener,
    reply_byte: u8,
) -> tokio::task::JoinHandle<Result<Vec<u8>, TaskError>> {
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await?;

        let mut ssl_request = [0u8; 8];
        sock.read_exact(&mut ssl_request).await?;
        assert_eq!(ssl_request, ssl_request_bytes().as_slice());

        sock.write_all(&[reply_byte]).await?;

        let mut received_after_negotiation = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = sock.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            received_after_negotiation.extend_from_slice(&chunk[..n]);
        }
        Ok(received_after_negotiation)
    })
}

#[tokio::test]
async fn postgres_tls_upgrade_with_matching_sni_is_spliced() -> TestResult {
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await?;
    let upstream_addr = upstream_listener.local_addr()?;

    let upstream_task = tokio::spawn(async move {
        let (mut sock, _) = upstream_listener.accept().await?;

        let mut ssl_request = [0u8; 8];
        sock.read_exact(&mut ssl_request).await?;
        sock.write_all(b"S").await?;

        let hello = client_hello_with_sni("api.example.com");
        let mut received_hello = vec![0u8; hello.len()];
        sock.read_exact(&mut received_hello).await?;
        assert_eq!(received_hello, hello);

        let payload = b"post-tls application data";
        let mut echoed = vec![0u8; payload.len()];
        sock.read_exact(&mut echoed).await?;
        assert_eq!(&echoed, payload);
        sock.write_all(payload).await?;
        Ok::<(), TaskError>(())
    });

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await?;
    let proxy_addr = proxy_listener.local_addr()?;

    let policy = NetworkPolicy::UserDefined {
        rules: vec![trogon_sandbox_contract::DomainRule {
            domain: "*.example.com".parse()?,
            action: trogon_sandbox_contract::DomainRuleAction::PassThrough,
        }],
        allow_ranges: vec![],
        deny_ranges: vec![],
        denied_domains: vec![],
        opaque_tunnels: trogon_sandbox_contract::OpaqueTunnelPolicy::Allow,
        request_rules: vec![],
    };
    let tls_intercept = test_tls_intercept_context()?;
    let proxy_task = tokio::spawn(async move {
        let (client, _) = proxy_listener.accept().await?;
        io::Result::Ok(
            handle_connection(
                client,
                &policy,
                upstream_addr.ip(),
                upstream_addr.port(),
                &test_resolver(),
                &tls_intercept,
            )
            .await,
        )
    });

    let mut client = TcpStream::connect(proxy_addr).await?;
    client.write_all(&ssl_request_bytes()).await?;

    let mut ssl_reply = [0u8; 1];
    client.read_exact(&mut ssl_reply).await?;
    assert_eq!(ssl_reply[0], b'S');

    let hello = client_hello_with_sni("api.example.com");
    client.write_all(&hello).await?;

    let payload = b"post-tls application data";
    client.write_all(payload).await?;

    let mut echoed = vec![0u8; payload.len()];
    client.read_exact(&mut echoed).await?;
    assert_eq!(&echoed, payload);

    drop(client);

    let outcome = proxy_task.await??;
    match outcome {
        ProxyOutcome::Completed { .. } => {}
        other => return Err(format!("expected Completed outcome, got {other:?}").into()),
    }

    upstream_task.await??;
    Ok(())
}

#[tokio::test]
async fn postgres_tls_upgrade_with_non_matching_sni_is_denied_and_upstream_sees_nothing_more() -> TestResult {
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await?;
    let upstream_addr = upstream_listener.local_addr()?;
    let upstream_task = spawn_fake_pg_upstream(upstream_listener, b'S');

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await?;
    let proxy_addr = proxy_listener.local_addr()?;

    let policy = NetworkPolicy::UserDefined {
        rules: vec![trogon_sandbox_contract::DomainRule {
            domain: "*.example.com".parse()?,
            action: trogon_sandbox_contract::DomainRuleAction::PassThrough,
        }],
        allow_ranges: vec![],
        deny_ranges: vec![],
        denied_domains: vec![],
        opaque_tunnels: trogon_sandbox_contract::OpaqueTunnelPolicy::Allow,
        request_rules: vec![],
    };
    let tls_intercept = test_tls_intercept_context()?;
    let proxy_task = tokio::spawn(async move {
        let (client, _) = proxy_listener.accept().await?;
        io::Result::Ok(
            handle_connection(
                client,
                &policy,
                upstream_addr.ip(),
                upstream_addr.port(),
                &test_resolver(),
                &tls_intercept,
            )
            .await,
        )
    });

    let mut client = TcpStream::connect(proxy_addr).await?;
    client.write_all(&ssl_request_bytes()).await?;

    let mut ssl_reply = [0u8; 1];
    client.read_exact(&mut ssl_reply).await?;
    assert_eq!(ssl_reply[0], b'S');

    let hello = client_hello_with_sni("evil.example.net");
    client.write_all(&hello).await?;

    // Anything written after this point must never reach upstream once
    // Deny is decided; the proxy must close both sockets first.
    let _ = client.write_all(b"should never arrive upstream").await;
    drop(client);

    let outcome = proxy_task.await??;
    assert!(matches!(outcome, ProxyOutcome::Denied(_)));

    let received_after_negotiation = upstream_task.await??;
    assert_eq!(received_after_negotiation, hello);
    Ok(())
}

#[tokio::test]
async fn postgres_plaintext_declined_is_always_denied() -> TestResult {
    // sslmode=require+ parity: a declined TLS upgrade must be denied even
    // when an IP-range rule would otherwise have allowed the destination -
    // otherwise a client could bypass all domain rules just by declining
    // TLS.
    for allow_ranges in [vec![], vec![allow_range("127.0.0.0/8")?]] {
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await?;
        let upstream_addr = upstream_listener.local_addr()?;

        let upstream_task = tokio::spawn(async move {
            let (mut sock, _) = upstream_listener.accept().await?;
            let mut ssl_request = [0u8; 8];
            sock.read_exact(&mut ssl_request).await?;
            sock.write_all(b"N").await?;
            // Nothing further should ever be written after a deny.
            let n = sock.read(&mut [0u8; 64]).await.unwrap_or(0);
            assert_eq!(n, 0, "upstream must see nothing past the N reply");
            Ok::<(), TaskError>(())
        });

        let proxy_listener = TcpListener::bind("127.0.0.1:0").await?;
        let proxy_addr = proxy_listener.local_addr()?;

        let policy = NetworkPolicy::UserDefined {
            rules: vec![trogon_sandbox_contract::DomainRule {
                domain: "*.example.com".parse()?,
                action: trogon_sandbox_contract::DomainRuleAction::PassThrough,
            }],
            allow_ranges,
            deny_ranges: vec![],
            denied_domains: vec![],
            opaque_tunnels: trogon_sandbox_contract::OpaqueTunnelPolicy::Allow,
            request_rules: vec![],
        };
        let tls_intercept = test_tls_intercept_context()?;
        let proxy_task = tokio::spawn(async move {
            let (client, _) = proxy_listener.accept().await?;
            io::Result::Ok(
                handle_connection(
                    client,
                    &policy,
                    upstream_addr.ip(),
                    upstream_addr.port(),
                    &test_resolver(),
                    &tls_intercept,
                )
                .await,
            )
        });

        let mut client = TcpStream::connect(proxy_addr).await?;
        client.write_all(&ssl_request_bytes()).await?;

        let mut ssl_reply = [0u8; 1];
        client.read_exact(&mut ssl_reply).await?;
        assert_eq!(ssl_reply[0], b'N');

        drop(client);
        let outcome = proxy_task.await??;
        assert!(matches!(outcome, ProxyOutcome::Denied(_)));
        upstream_task.await??;
    }
    Ok(())
}

#[tokio::test]
async fn postgres_gss_enc_request_is_denied_without_contacting_upstream() -> TestResult {
    // sslmode=require+ parity: GSSAPI-encrypted negotiation is rejected
    // outright, before any upstream connection is attempted, since there
    // is no SNI-equivalent to evaluate domain rules against.
    let mut gss_request = Vec::with_capacity(8);
    gss_request.extend_from_slice(&8u32.to_be_bytes());
    gss_request.extend_from_slice(&80_877_104u32.to_be_bytes());

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await?;
    let proxy_addr = proxy_listener.local_addr()?;

    // No listener bound on this address/port: if the proxy tried to
    // connect upstream, it would fail with a connect error rather than
    // returning Denied.
    let unreachable_addr: SocketAddr = "127.0.0.1:1".parse()?;

    let policy = NetworkPolicy::UserDefined {
        rules: vec![],
        allow_ranges: vec![allow_range("127.0.0.0/8")?],
        deny_ranges: vec![],
        denied_domains: vec![],
        opaque_tunnels: trogon_sandbox_contract::OpaqueTunnelPolicy::Allow,
        request_rules: vec![],
    };
    let tls_intercept = test_tls_intercept_context()?;
    let proxy_task = tokio::spawn(async move {
        let (client, _) = proxy_listener.accept().await?;
        io::Result::Ok(
            handle_connection(
                client,
                &policy,
                unreachable_addr.ip(),
                unreachable_addr.port(),
                &test_resolver(),
                &tls_intercept,
            )
            .await,
        )
    });

    let mut client = TcpStream::connect(proxy_addr).await?;
    client.write_all(&gss_request).await?;
    drop(client);

    let outcome = proxy_task.await??;
    assert!(matches!(outcome, ProxyOutcome::Denied(_)));
    Ok(())
}
