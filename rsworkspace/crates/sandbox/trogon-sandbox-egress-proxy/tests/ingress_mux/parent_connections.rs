//! The connections to a parent proxy that plain requests share.

use std::time::Instant;

use super::*;

/// One connection a parent proxy accepted: the requests it carried, when it
/// last answered one, and when the proxy closed it.
#[derive(Debug, Clone, Default)]
struct ParentConnection {
    requests: usize,
    answered: Option<Instant>,
    closed: Option<Instant>,
}

type ParentLog = Arc<Mutex<Vec<ParentConnection>>>;

async fn next_head(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte).await {
            Ok(1..) => head.push(byte[0]),
            _ => return None,
        }
    }
    Some(String::from_utf8_lossy(&head).into_owned())
}

/// Whether the recording parent closes a connection after an answer that
/// says `Connection: close`, or keeps it open whatever it said.
#[derive(Clone, Copy)]
enum ParentCloses {
    AsItSays,
    Never,
}

/// A parent proxy that answers each request with `extra` in its head, holding
/// every answer until `hold` requests have come in.
fn note(log: &ParentLog, index: usize, update: impl FnOnce(&mut ParentConnection)) {
    if let Ok(mut connections) = log.lock()
        && let Some(connection) = connections.get_mut(index)
    {
        update(connection);
    }
}

async fn recording_parent(extra: &'static str, hold: usize, closes: ParentCloses) -> TestResult<(u16, ParentLog)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let log = ParentLog::default();
    let recorded = Arc::clone(&log);
    let (arrived, _) = tokio::sync::watch::channel(0usize);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let recorded = Arc::clone(&recorded);
            let arrived = arrived.clone();
            tokio::spawn(async move {
                let index = {
                    let Ok(mut log) = recorded.lock() else {
                        return;
                    };
                    log.push(ParentConnection::default());
                    log.len() - 1
                };
                let mut gate = arrived.subscribe();
                while next_head(&mut stream).await.is_some() {
                    note(&recorded, index, |connection| connection.requests += 1);
                    arrived.send_modify(|count| *count += 1);
                    let _ = gate.wait_for(|count| *count >= hold).await;
                    let response = format!("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n{extra}\r\nok");
                    if stream.write_all(response.as_bytes()).await.is_err() {
                        return;
                    }
                    note(&recorded, index, |connection| {
                        connection.answered = Some(Instant::now());
                    });
                    if matches!(closes, ParentCloses::AsItSays) && extra.contains("close") {
                        return;
                    }
                }
                note(&recorded, index, |connection| {
                    connection.closed = Some(Instant::now());
                });
            });
        }
    });
    Ok((port, log))
}

async fn behind_recording_parent(extra: &'static str, hold: usize) -> TestResult<(Harness, ParentLog)> {
    behind_parent_stripping(extra, hold, ParentCloses::AsItSays, ResponseHeaderStrip::default()).await
}

async fn behind_parent_stripping(
    extra: &'static str,
    hold: usize,
    closes: ParentCloses,
    strip: ResponseHeaderStrip,
) -> TestResult<(Harness, ParentLog)> {
    let (port, log) = recording_parent(extra, hold, closes).await?;
    let url = ParentProxyUrl::new(&format!("http://127.0.0.1:{port}"))?;
    let options = NetworkOptions::default()
        .with_parent_proxy(ParentProxy::new(Some(url), None, NoProxy::new(""))?)
        .with_strip_response_headers(strip)
        .with_reasoned_refusals();
    Ok((start_resolving_to_metadata(options).await?, log))
}

fn stripping(name: &str) -> TestResult<ResponseHeaderStrip> {
    Ok(ResponseHeaderStrip::new([StrippedHeader::new(name)?]))
}

async fn get_through(stream: &mut TcpStream, path: &str) -> TestResult {
    stream.write_all(proxied("GET", 80, path, "", "").as_bytes()).await?;
    let (head, body) = read_response(stream).await?;
    assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
    assert_eq!(body, "ok");
    Ok(())
}

/// What the parent saw, once the proxy has had time to free the connection
/// its last answer came on.
async fn settled(log: &ParentLog) -> TestResult<Vec<ParentConnection>> {
    tokio::time::sleep(Duration::from_millis(100)).await;
    Ok(lock(log)?.clone())
}

async fn closed(log: &ParentLog, index: usize) -> TestResult<ParentConnection> {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let connection = lock(log)?
                .get(index)
                .cloned()
                .ok_or("the parent saw no such connection")?;
            if connection.closed.is_some() {
                return TestResult::Ok(connection);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| "the proxy kept the parent connection open")?
}

fn free_for(connection: &ParentConnection) -> TestResult<Duration> {
    let closed = connection.closed.ok_or("the connection never closed")?;
    let answered = connection.answered.ok_or("the connection never answered")?;
    Ok(closed - answered)
}

#[tokio::test]
async fn plain_requests_from_every_client_share_a_freed_parent_connection() -> TestResult {
    let (h, log) = behind_recording_parent("", 1).await?;
    let mut first = TcpStream::connect(h.addr).await?;
    get_through(&mut first, "/a").await?;
    get_through(&mut first, "/b").await?;
    settled(&log).await?;
    let mut second = TcpStream::connect(h.addr).await?;
    get_through(&mut second, "/c").await?;
    let seen = settled(&log).await?;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].requests, 3);
    assert!(seen[0].closed.is_none(), "{seen:?}");
    Ok(())
}

#[tokio::test]
async fn concurrent_plain_requests_each_open_a_parent_connection_that_a_later_one_reuses() -> TestResult {
    let (h, log) = behind_recording_parent("", 3).await?;
    let mut clients = Vec::new();
    for _ in 0..3 {
        clients.push(TcpStream::connect(h.addr).await?);
    }
    let mut pending = tokio::task::JoinSet::new();
    for (index, mut client) in clients.into_iter().enumerate() {
        pending.spawn(async move {
            get_through(&mut client, &format!("/{index}")).await?;
            TestResult::Ok(client)
        });
    }
    let clients = pending.join_all().await.into_iter().collect::<TestResult<Vec<_>>>()?;
    settled(&log).await?;
    let mut later = TcpStream::connect(h.addr).await?;
    get_through(&mut later, "/later").await?;
    let seen = settled(&log).await?;
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert_eq!(seen.iter().map(|c| c.requests).sum::<usize>(), 4);
    drop(clients);
    Ok(())
}

#[tokio::test]
async fn a_parent_connection_left_free_for_five_seconds_is_closed() -> TestResult {
    let (h, log) = behind_recording_parent("", 1).await?;
    let mut client = TcpStream::connect(h.addr).await?;
    get_through(&mut client, "/a").await?;
    let connection = closed(&log, 0).await?;
    let free = free_for(&connection)?;
    assert!(
        (Duration::from_millis(4800)..Duration::from_millis(5800)).contains(&free),
        "{free:?}"
    );
    get_through(&mut client, "/b").await?;
    assert_eq!(settled(&log).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_keep_alive_timeout_frees_a_parent_connection_for_a_second_less() -> TestResult {
    let (h, log) = behind_recording_parent("Keep-Alive: timeout=2\r\n", 1).await?;
    let mut client = TcpStream::connect(h.addr).await?;
    get_through(&mut client, "/a").await?;
    let free = free_for(&closed(&log, 0).await?)?;
    assert!(
        (Duration::from_millis(800)..Duration::from_millis(1800)).contains(&free),
        "{free:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_keep_alive_timeout_of_a_second_keeps_no_parent_connection() -> TestResult {
    let (h, log) = behind_recording_parent("Keep-Alive: timeout=1\r\n", 1).await?;
    let mut client = TcpStream::connect(h.addr).await?;
    get_through(&mut client, "/a").await?;
    let free = free_for(&closed(&log, 0).await?)?;
    assert!(free < Duration::from_millis(500), "{free:?}");
    get_through(&mut client, "/b").await?;
    assert_eq!(settled(&log).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_parent_that_closes_its_connections_gets_one_per_request() -> TestResult {
    let (h, log) = behind_recording_parent("Connection: close\r\n", 1).await?;
    for path in ["/a", "/b", "/c"] {
        let mut client = TcpStream::connect(h.addr).await?;
        get_through(&mut client, path).await?;
    }
    let seen = settled(&log).await?;
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(seen.iter().all(|c| c.requests == 1), "{seen:?}");
    Ok(())
}

#[tokio::test]
async fn a_keep_alive_timeout_is_read_before_the_response_strip_drops_it() -> TestResult {
    let (h, log) = behind_parent_stripping(
        "Keep-Alive: timeout=2\r\n",
        1,
        ParentCloses::Never,
        stripping("keep-alive")?,
    )
    .await?;
    let mut client = TcpStream::connect(h.addr).await?;
    get_through(&mut client, "/a").await?;
    let free = free_for(&closed(&log, 0).await?)?;
    assert!(
        (Duration::from_millis(800)..Duration::from_millis(1800)).contains(&free),
        "{free:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_parent_connection_close_is_read_before_the_response_strip_drops_it() -> TestResult {
    let (h, log) = behind_parent_stripping(
        "Connection: close\r\n",
        1,
        ParentCloses::Never,
        stripping("connection")?,
    )
    .await?;
    let mut client = TcpStream::connect(h.addr).await?;
    get_through(&mut client, "/a").await?;
    settled(&log).await?;
    get_through(&mut client, "/b").await?;
    let seen = settled(&log).await?;
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen.iter().all(|c| c.requests == 1), "{seen:?}");
    Ok(())
}
