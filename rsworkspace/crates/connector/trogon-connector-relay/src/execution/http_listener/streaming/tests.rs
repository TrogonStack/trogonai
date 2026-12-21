use super::*;
use crate::execution::HttpEffectResponse;
use std::time::Duration;
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn provisional_bytes_precede_the_receipt_and_only_confirmed_counts_close_cleanly() {
    for receipt in [Some(3), Some(4), None] {
        let (mut listener, mut peer) = tokio::io::duplex(512);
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
                &mut listener,
                rx,
                handle,
                watch::channel(ResponseMode::ModelStream).1,
                IngressDeadline::start(Duration::from_secs(1)),
                IngressDeadline::start(Duration::from_secs(2)),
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
            assert!(result.unwrap().is_none());
            assert_eq!(end, b"0\r\n\r\n");
        } else {
            assert!(result.is_err());
            assert!(end.is_empty());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_unverified_stream_or_finite_fallback_keeps_the_original_deadline() {
    for initial in [ResponseMode::Buffered, ResponseMode::ModelStream] {
        let mut socket = tokio::io::sink();
        let (_sender, receiver) = mpsc::channel(1);
        let (mode, observed) = watch::channel(initial);
        let start = tokio::time::Instant::now();
        let handle = async move {
            if initial == ResponseMode::ModelStream {
                tokio::time::sleep(Duration::from_secs(12)).await;
                mode.send_replace(ResponseMode::Buffered);
            }
            std::future::pending::<IngressResponse>().await
        };
        let result = forward(
            &mut socket,
            receiver,
            handle,
            observed,
            IngressDeadline::start(Duration::from_secs(30)),
            IngressDeadline::start(Duration::from_secs(60)),
            4096,
        )
        .await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(start.elapsed(), Duration::from_secs(30));
    }
}

#[tokio::test(start_paused = true)]
async fn verified_dispatch_can_wait_for_a_late_first_event() {
    let mut socket = tokio::io::sink();
    let (sender, receiver) = mpsc::channel(1);
    let (mode, observed) = watch::channel(ResponseMode::Buffered);
    let handle = async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        mode.send_replace(ResponseMode::ModelStream);
        tokio::time::sleep(Duration::from_secs(32)).await;
        sender.send(b"abc".to_vec()).await.unwrap();
        IngressResponse::from_upstream(HttpEffectResponse::from_stream(3))
    };
    let result = forward(
        &mut socket,
        receiver,
        handle,
        observed,
        IngressDeadline::start(Duration::from_secs(30)),
        IngressDeadline::start(Duration::from_secs(60)),
        4096,
    )
    .await;
    assert!(result.unwrap().is_none());
}
