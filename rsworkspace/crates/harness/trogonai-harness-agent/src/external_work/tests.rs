use std::sync::atomic::{AtomicUsize, Ordering};

use trogonai_harness_types::{ContentHash, ToolCall, ToolCallId, ToolName};

use super::*;

struct ScriptedAuthority {
    checks: AtomicUsize,
    unavailable_checks: usize,
}

#[async_trait(?Send)]
impl ExternalDispatchAuthority for ScriptedAuthority {
    fn check(&self) -> Result<(), HandoffError> {
        let seen = self.checks.fetch_add(1, Ordering::SeqCst);
        if seen < self.unavailable_checks {
            Err(HandoffError::Storage(JournalStoreError::Unavailable))
        } else {
            Ok(())
        }
    }
}

struct CountingTransport {
    dispatches: AtomicUsize,
}

#[async_trait(?Send)]
impl ExternalTransport for CountingTransport {
    fn producer(&self) -> &ProducerId {
        unimplemented!("the claimed path does not read the producer")
    }

    async fn dispatch(&self, operation: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError> {
        self.dispatches.fetch_add(1, Ordering::SeqCst);
        Ok(ExternalAcceptance {
            producer: ProducerId::new("producer").unwrap(),
            operation: operation.id.clone(),
            request_digest: operation.request_digest,
            id: ExternalAcceptanceId::new("accepted").unwrap(),
        })
    }

    async fn lookup(&self, _operation: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError> {
        Ok(ExternalLookup::Absent)
    }
}

fn operation() -> RegisteredOperation {
    RegisteredOperation {
        id: ExternalOperationId::new("operation").unwrap(),
        call: ToolCall::local(
            ToolCallId::new("call").unwrap(),
            ToolName::new("remote_read").unwrap(),
            "{}".into(),
        ),
        request_digest: ContentHash::of(b"request"),
    }
}

#[test]
fn unavailable_authority_does_not_spin_or_send() {
    let transport = CountingTransport {
        dispatches: AtomicUsize::new(0),
    };
    let authority = ScriptedAuthority {
        checks: AtomicUsize::new(0),
        unavailable_checks: 1,
    };
    let result = futures_executor::block_on(transport.dispatch_claimed(&operation(), &authority));
    assert_eq!(result, Err(ExternalTransportError::Indeterminate));
    assert_eq!(transport.dispatches.load(Ordering::SeqCst), 0);
    assert_eq!(authority.checks.load(Ordering::SeqCst), 1);
}

#[test]
fn lost_authority_stays_indeterminate_without_sending() {
    struct Fenced;
    #[async_trait(?Send)]
    impl ExternalDispatchAuthority for Fenced {
        fn check(&self) -> Result<(), HandoffError> {
            Err(HandoffError::Fenced)
        }
    }
    let transport = CountingTransport {
        dispatches: AtomicUsize::new(0),
    };
    let result = futures_executor::block_on(transport.dispatch_claimed(&operation(), &Fenced));
    assert_eq!(result, Err(ExternalTransportError::Indeterminate));
    assert_eq!(transport.dispatches.load(Ordering::SeqCst), 0);
}
