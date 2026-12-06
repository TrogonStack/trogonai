use std::sync::atomic::{AtomicUsize, Ordering};

use futures_executor::block_on;
use trogonai_harness_types::ToolCallId;

use crate::command::{Command, CreateCommand, CreateInput};
use crate::lifecycle::Mode;
use crate::operation::OutcomeCode;
use crate::outcome::{OutcomeReport, OutcomeStatus};

use super::*;

struct RecordingProvider {
    calls: AtomicUsize,
    last_invocation: std::sync::Mutex<Option<String>>,
}

impl RecordingProvider {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            last_invocation: std::sync::Mutex::new(None),
        }
    }
}

#[async_trait(?Send)]
impl SubagentProvider for RecordingProvider {
    async fn execute(
        &self,
        command: &Command,
        invocation_id: &ToolCallId,
        _trace_parent: Option<SpanContext>,
    ) -> Outcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_invocation.lock().expect("lock") = Some(invocation_id.as_str().to_owned());
        assert!(matches!(command, Command::Create(_)));
        Outcome {
            operation_id: crate::name::OperationId::new("executed").expect("operation id"),
            child_id: None,
            cursor: None,
            report: OutcomeReport::Reached {
                status: OutcomeStatus::Reached(OutcomeCode::Created),
                requested: "executed".to_owned(),
                verbatim: false,
            },
        }
    }
}

#[test]
fn provider_forwards_the_checked_command_and_invocation_identity() {
    let provider = RecordingProvider::new();
    let command = Command::Create(
        CreateCommand::validated(CreateInput {
            prompt: Some("review this".to_owned()),
            mode: Some(Mode::OneOff),
            name: Some("reviewer".to_owned()),
            model: None,
            effort: None,
            permission_mode: None,
            notifications: None,
            access: None,
            isolation: None,
        })
        .expect("a valid create"),
    );
    let invocation = ToolCallId::new("q-call").expect("invocation id");

    let outcome = block_on(provider.execute(&command, &invocation, None));

    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        provider.last_invocation.lock().expect("lock").as_deref(),
        Some("q-call")
    );
    assert!(outcome.ok());
}
