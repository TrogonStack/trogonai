use uuid::Uuid;

use super::{PreissuedSessionReviewError, require_turn};

#[test]
fn nil_turn_id_is_rejected_before_claiming_inventory() {
    assert!(matches!(
        require_turn(Uuid::nil()),
        Err(PreissuedSessionReviewError::Turn)
    ));
}

#[test]
fn non_nil_turn_id_is_accepted() {
    assert!(require_turn(Uuid::new_v4()).is_ok());
}

#[test]
fn review_errors_keep_prompt_and_credentials_out_of_display() {
    let error = PreissuedSessionReviewError::Turn;
    let shown = error.to_string();
    assert_eq!(shown, "invalid Session turn arguments");
    assert!(!shown.to_lowercase().contains("prompt"));
    assert!(!shown.to_lowercase().contains("cred"));
    assert!(!format!("{error:?}").contains("nats"));
}
