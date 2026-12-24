//! Executable example for `docs/errors.md`.

use durable_nats_sdk::error::ClientError;

fn needs_reconciliation(error: &ClientError) -> bool {
    error.is_ambiguous_reply()
}

#[test]
fn ambiguous_reply_helper_matches_the_guide() {
    let unknown = ClientError::ServerError {
        code: 418,
        message: "future".to_owned(),
    };
    let malformed =
        ClientError::MalformedReply(serde_json::from_str::<serde_json::Value>("{").unwrap_err());
    let known = ClientError::ServerError {
        code: 400,
        message: "bad request".to_owned(),
    };

    assert!(needs_reconciliation(&unknown));
    assert!(needs_reconciliation(&malformed));
    assert!(!needs_reconciliation(&known));
    assert!(!needs_reconciliation(&ClientError::AwaitTimeout));
}
