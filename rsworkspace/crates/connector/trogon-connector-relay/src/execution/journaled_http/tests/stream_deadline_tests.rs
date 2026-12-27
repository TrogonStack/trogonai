use super::*;
use crate::execution::http_admission::{ResponseMode, StreamSender, stream_channel};
use crate::execution::http_ingress::{IngressDeadline, IngressResponse};
use crate::execution::http_listener::streaming::{Deadlines, forward};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;

struct TimedReply {
    sender: StreamSender,
    after: Duration,
}

impl HttpEffectPort<TimedReply> for FakeEffect {
    type Error = FakeError;

    async fn send(
        &self,
        request: PinnedHttpRequest<TimedReply>,
        authorization: SendAuthorization,
    ) -> Result<HttpEffectResponse, Self::Error> {
        assert_eq!(authorization.invocation_id(), request.invocation_id());
        self.calls.fetch_add(1, Ordering::SeqCst);
        let reply = request.request();
        reply.sender.mode.send_replace(ResponseMode::ModelStream);
        tokio::time::sleep(reply.after).await;
        reply.sender.mark_buffered();
        if self.fail {
            Err(FakeError)
        } else {
            Ok(HttpEffectResponse::new(429, b"quota".to_vec()))
        }
    }
}

async fn deliver(after: Duration, effect: FakeEffect) -> (std::io::Result<()>, Duration, Vec<u8>) {
    let expected = if effect.fail {
        ReplayStatus::OutcomeUnknown
    } else {
        ReplayStatus::Completed
    };
    let mut journal = FaultyJournal::new(DeciderJournal::new(InMemoryStore::new()));
    journal.terminal_delay = Some(Duration::from_secs(3));
    let exec = executor(journal, FakeAcquisition::new(), FakeRevalidator::new(1), effect);
    let invocation = admitted_invocation();
    let (sender, receiver) = stream_channel(1);
    let mode = sender.mode.subscribe();
    let (socket, mut peer) = tokio::io::duplex(4096);
    let start = Instant::now();
    let deadlines = Deadlines {
        buffered: IngressDeadline::start(Duration::from_secs(30)),
        stream: IngressDeadline::start(Duration::from_secs(60)),
    };
    let handle = async {
        let outcome = exec
            .execute(&invocation, TimedReply { sender, after }, 7)
            .await
            .unwrap();
        IngressResponse::from_outcome(outcome)
    };
    let mut bytes = Vec::new();
    let (result, closed_at) = tokio::join!(
        forward(socket, receiver, handle, mode, deadlines, "POST", 4096),
        async {
            peer.read_to_end(&mut bytes).await.unwrap();
            start.elapsed()
        }
    );
    let replay = exec.execute(&invocation, request(), 7).await.unwrap();
    assert_eq!(replay, JournaledHttpOutcome::Replay(expected));
    assert_eq!(exec.effect().calls(), 1);
    (result, closed_at, bytes)
}

#[tokio::test(start_paused = true)]
async fn late_classification_delivers_the_terminal_reply_within_the_stream_budget() {
    for effect in [FakeEffect::new(), FakeEffect::failing()] {
        let failed = effect.fail;
        let (result, closed_at, bytes) = deliver(Duration::from_secs(32), effect).await;
        result.unwrap();
        assert_eq!(closed_at, Duration::from_secs(35));
        if failed {
            assert!(bytes.starts_with(b"HTTP/1.1 504 "));
            assert!(bytes.ends_with(b"\r\n\r\n"));
        } else {
            assert!(bytes.starts_with(b"HTTP/1.1 429 "));
            assert!(bytes.ends_with(b"\r\n\r\nquota"));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn early_classification_closes_the_socket_on_time_without_cancelling_the_terminal_write() {
    for effect in [FakeEffect::new(), FakeEffect::failing()] {
        let (result, closed_at, bytes) = deliver(Duration::from_secs(29), effect).await;
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert_eq!(closed_at, Duration::from_secs(30));
        assert!(bytes.is_empty());
    }
}
