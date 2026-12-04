use std::collections::VecDeque;

use async_trait::async_trait;
use trogonai_harness_host::Received;
use trogonai_harness_host::memory::FixedClock;

use super::*;
use crate::protocol::CURRENT_PROTOCOL_REVISION;
use crate::result::{ActionOutcome, StructuredError, StructuredErrorCode};

struct CancelDuringReceive {
    chunks: VecDeque<Vec<u8>>,
    sent: Vec<Vec<u8>>,
    clock: FixedClock,
    cancel: CancelToken,
    reads: usize,
}

#[async_trait]
impl PrivateConnection for CancelDuringReceive {
    async fn receive_exact(&mut self, _: usize, _: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        panic!("Start settlement must retain fragmented reads")
    }

    async fn receive(&mut self, within: Duration) -> Result<Received, PrivateListenerError> {
        self.reads += 1;
        if self.reads == 2 {
            self.cancel.cancel();
        }
        self.clock.advance(within);
        Ok(self.chunks.pop_front().map_or(Received::Closed, Received::Bytes))
    }

    async fn respond(&mut self, bytes: &[u8]) -> Result<(), PrivateListenerError> {
        self.sent.push(bytes.to_vec());
        Ok(())
    }
}

#[test]
fn caller_cancellation_inside_a_start_exchange_retains_its_correlated_settlement_reply() {
    for caller_cancels in [true, false] {
        let correlation = CorrelationId::new(NonZeroU64::new(7).expect("positive"));
        let frame = encode_frame(
            CURRENT_PROTOCOL_REVISION,
            ProtocolCapabilities::from_bits(0),
            Some(correlation),
            &MessagePayload::Response(Box::new(ActionOutcome::Failure(StructuredError {
                action: crate::lifecycle::Action::Start,
                code: StructuredErrorCode::Cancelled,
                session_id: None,
                retryable: false,
            }))),
        )
        .expect("response frame");
        let cancellation_frame = encode_frame(
            CURRENT_PROTOCOL_REVISION,
            ProtocolCapabilities::from_bits(0),
            Some(correlation),
            &MessagePayload::Cancel,
        )
        .expect("cancellation frame");
        let caller = CancelToken::new();
        let local = CancelToken::new();
        let stop = CancelToken::new();
        let cancellation = RequestCancellation {
            local: local.clone(),
            caller: Some(caller.clone()),
        };
        let mut connection = CancelDuringReceive {
            chunks: frame.chunks(7).map(<[u8]>::to_vec).collect(),
            sent: Vec::new(),
            clock: FixedClock::new(),
            cancel: if caller_cancels { caller.clone() } else { local.clone() },
            reads: 0,
        };
        let clock = connection.clock.clone();
        assert!(!cancellation.is_cancelled());
        let response = futures_executor::block_on(read_start_response(
            &mut connection,
            &cancellation,
            &stop,
            &clock,
            &cancellation_frame,
        ))
        .expect("the host's complete settlement reply remains owned");
        assert_eq!(response.envelope().kind().correlation_id(), Some(correlation));
        assert_eq!(connection.sent, [cancellation_frame]);
        assert_eq!(connection.reads, frame.chunks(7).count());
        assert_eq!(caller.is_cancelled(), caller_cancels);
        assert_eq!(local.is_cancelled(), !caller_cancels);
        assert!(!stop.is_cancelled(), "cleanup admission remains possible");
    }
}
