//! Unit tests.

use super::*;
use trogonai_harness_types::{ProviderCompletion, ToolCallId, ToolName};

fn observe(app: &mut ApplicationAuthority) {
    let call = ToolCall::local(
        ToolCallId::new("create-child").unwrap(),
        ToolName::new("subagent").unwrap(),
        r#"{"command":{"create":{"name":"worker","mode":"persistent"}}}"#.to_owned(),
    );
    app.observe(
        ProviderStreamId(1),
        ProviderId::Gateway,
        &StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![call],
            ..Default::default()
        })),
    )
    .unwrap();
    let current = trogonai_harness_subagent::create_store::Record::new(SessionId::new("root").unwrap());
    let mut next = current.clone();
    next.reserve_identity(
        "create-child",
        trogonai_harness_subagent::operation::OperationIdentitySource::Model,
    )
    .unwrap();
    let prepared = app.prepare_reservations(&current, &next).unwrap();
    app.reservations_committed(prepared);
}

#[test]
fn provider_admission_binds_one_epoch_child_and_operation_family() {
    let mut app = ApplicationAuthority::default();
    observe(&mut app);
    let child = SessionId::new("first-child").unwrap();
    let operation = BoundOperationId::issued("create-child", OperationSource::Model, 1).to_string();
    assert!(app.operation(2, &operation, &child).is_ok());
    assert!(app.operation(2, &operation, &child).is_ok());
    assert!(
        app.operation(2, &operation, &SessionId::new("second-child").unwrap())
            .is_err()
    );
    assert!(app.operation(3, &operation, &child).is_err());
    let replay = BoundOperationId::issued("create-child", OperationSource::Model, 2).to_string();
    assert!(app.operation(2, &replay, &child).is_err());
    observe(&mut app);
    assert!(app.operation(2, &replay, &child).is_err());
    let other_account = ApplicationAuthority::default();
    assert!(other_account.calls.is_empty());
}

#[test]
fn expired_or_unobserved_provider_calls_do_not_authorize_operations() {
    let mut app = ApplicationAuthority::default();
    let child = SessionId::new("child").unwrap();
    let operation = BoundOperationId::issued("create-child", OperationSource::Model, 1).to_string();
    assert!(app.operation(2, &operation, &child).is_err());
    observe(&mut app);
    app.calls
        .get_mut(&(ProviderStreamId(1), "create-child".to_owned()))
        .unwrap()
        .issued = Instant::now() - CALL_LIFETIME;
    assert!(app.operation(2, &operation, &child).is_err());
    let human = BoundOperationId::issued("create-child", OperationSource::Human, 1).to_string();
    assert!(app.operation(2, &human, &child).is_err());
}
