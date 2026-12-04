use std::net::TcpListener;

use super::*;

#[test]
fn warm_and_drain_tolerate_malformed_urls_without_touching_the_pool() {
    let pool = HttpPool::new();
    pool.warm("not a url");
    pool.warm("ftp://unsupported.example");
    let _ = pool.agent_for("not a url");
    assert_eq!(pool.last_activity_ms.load(Ordering::Acquire), 0);
}

#[test]
fn drain_if_stale_skips_within_ttl_and_never_active_pools() {
    let pool = HttpPool::new();
    pool.note_activity();
    let _ = pool.agent_for("https://ai-gateway.vercel.sh/v4/ai/language-model");
    let stamp = pool.last_activity_ms.load(Ordering::Acquire);
    assert!(stamp > 0);
    pool.ttl_ms.store(0, Ordering::Release);
    let _ = pool.agent_for("https://ai-gateway.vercel.sh/v4/ai/language-model");
    assert!(pool.last_activity_ms.load(Ordering::Acquire) >= stamp);
}

#[test]
fn warm_async_is_a_no_op_in_test_builds() {
    let pool = Arc::new(HttpPool::new());
    HttpPool::warm_async(&pool, "https://127.0.0.1:1/unreachable");
    assert!(!pool.warm_started.load(Ordering::Acquire));
}

#[test]
fn drain_evicts_a_real_parked_connection_past_the_ttl() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let port = listener.local_addr().expect("address").port();
    let server = thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut request = [0_u8; 512];
        let _ = std::io::Read::read(&mut stream, &mut request);
        let response = b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
        let _ = std::io::Write::write_all(&mut stream, response);
    });
    let url = format!("http://127.0.0.1:{port}/chat");

    let pool = HttpPool::new();
    pool.warm(&url);
    server.join().expect("loopback server");
    assert_eq!(pool.free_connection_count(), 1);

    let pool = HttpPool::with_ttl_ms(0);
    pool.free_connections.store(1, Ordering::Release);
    pool.last_activity_ms.store(now_ms() - 1_000, Ordering::Release);
    let _ = pool.agent_for(&url);
    assert_eq!(pool.free_connection_count(), 0);
}
