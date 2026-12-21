use super::*;
use crate::execution::HttpEffectResponse;
use std::time::Duration;
use tokio::io::AsyncReadExt;

fn deadlines() -> Deadlines {
    Deadlines {
        buffered: IngressDeadline::start(Duration::from_secs(30)),
        stream: IngressDeadline::start(Duration::from_secs(60)),
    }
}

#[tokio::test]
async fn provisional_bytes_precede_the_receipt_and_only_confirmed_counts_close_cleanly() {
    for receipt in [Some(3), Some(4), None] {
        let (listener, mut peer) = tokio::io::duplex(512);
        let (tx, rx) = mpsc::channel(1);
        let (sent, observed) = tokio::sync::oneshot::channel();
        let handle = async move {
            tx.send(b"abc".to_vec()).await.unwrap();
            observed.await.unwrap();
            drop(tx);
            match receipt {
                Some(bytes) => IngressResponse::from_upstream(HttpEffectResponse::from_stream(bytes)),
                None => IngressResponse::from_failure(super::super::IngressFailure::ProviderOutcomeUnknown),
            }
        };
        let serve = async move {
            forward(
                listener,
                rx,
                handle,
                watch::channel(ResponseMode::ModelStream).1,
                deadlines(),
                "POST",
                4096,
            )
            .await
        };
        let read = async move {
            let mut first = Vec::new();
            while !first.ends_with(b"3\r\nabc\r\n") {
                first.push(peer.read_u8().await.unwrap());
            }
            let head = String::from_utf8(first).unwrap();
            assert!(head.contains("transfer-encoding: chunked\r\n"));
            assert!(head.contains("trogon-connection-response: upstream\r\n"));
            sent.send(()).unwrap();
            let mut end = Vec::new();
            peer.read_to_end(&mut end).await.unwrap();
            end
        };
        let (result, end) = tokio::join!(serve, read);
        if receipt == Some(3) {
            result.unwrap();
            assert_eq!(end, b"0\r\n\r\n");
        } else {
            assert!(result.is_err());
            assert!(end.is_empty());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_unverified_stream_or_finite_fallback_keeps_the_original_deadline() {
    for initial in [ResponseMode::Pending, ResponseMode::ModelStream] {
        let (sender, receiver) = mpsc::channel(1);
        let (mode, observed) = watch::channel(initial);
        let start = tokio::time::Instant::now();
        let handle = async move {
            if initial == ResponseMode::ModelStream {
                tokio::time::sleep(Duration::from_secs(12)).await;
                mode.send_replace(ResponseMode::Buffered(tokio::time::Instant::now()));
                sender.closed().await;
                return IngressResponse::from_failure(super::super::IngressFailure::ProviderOutcomeUnknown);
            }
            std::future::pending::<IngressResponse>().await
        };
        let result = forward(tokio::io::sink(), receiver, handle, observed, deadlines(), "POST", 4096).await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(start.elapsed(), Duration::from_secs(30));
    }
}

#[tokio::test(start_paused = true)]
async fn verified_dispatch_can_wait_for_a_late_first_event() {
    let (sender, receiver) = mpsc::channel(1);
    let (mode, observed) = watch::channel(ResponseMode::Pending);
    let handle = async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        mode.send_replace(ResponseMode::ModelStream);
        tokio::time::sleep(Duration::from_secs(32)).await;
        sender.send(b"abc".to_vec()).await.unwrap();
        IngressResponse::from_upstream(HttpEffectResponse::from_stream(3))
    };
    forward(tokio::io::sink(), receiver, handle, observed, deadlines(), "POST", 4096)
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_blocked_socket_cannot_drain_past_the_absolute_release_deadline() {
    for finite in [true, false] {
        let (sender, receiver) = crate::execution::http_admission::stream_channel(1);
        let mode = sender.mode.subscribe();
        let (socket, _peer) = tokio::io::duplex(1);
        let start = tokio::time::Instant::now();
        let limits = Deadlines {
            buffered: IngressDeadline::start(Duration::from_secs(30)),
            stream: IngressDeadline::start(Duration::from_secs(15)),
        };
        tokio::time::advance(Duration::from_secs(2)).await;
        let handle = async move {
            sender.mode.send_replace(ResponseMode::ModelStream);
            if finite {
                sender.mark_buffered();
                IngressResponse::from_upstream(HttpEffectResponse::new(200, b"finite".to_vec()))
            } else {
                sender.chunks.send(b"abc".to_vec()).await.unwrap();
                IngressResponse::from_upstream(HttpEffectResponse::from_stream(3))
            }
        };
        let result = forward(socket, receiver, handle, mode, limits, "POST", 4096).await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(start.elapsed(), Duration::from_secs(15));
    }
}
