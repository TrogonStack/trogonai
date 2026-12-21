use super::*;
use crate::command::{Command, CommandInput, LifecycleInput};
use crate::fingerprint::OperationRequestFingerprintInput;
use crate::lifecycle::LifecycleAction;

fn cancelling() -> Command {
    Command::validated(CommandInput {
        lifecycle: Some(LifecycleInput {
            id: "child-1".to_owned(),
            action: LifecycleAction::Cancel,
        }),
        ..CommandInput::default()
    })
    .expect("cancelling a child is a command")
}

#[test]
fn a_receipt_says_what_was_asked_for_and_what_was_done_about_it() {
    let command = cancelling();
    let request = RequestFingerprint::of(&OperationRequestFingerprintInput::new(&command, "root", "child-1"));
    let receipt = OperationReceipt {
        id: OperationId::new("op-1").expect("an id is text"),
        request_fingerprint: request,
        fingerprint: OperationFingerprint::from_request(request, None),
        code: OutcomeCode::LifecycleChanged,
        target_id: SessionId::new("child-1").expect("an id is a name"),
        generation: 4,
        event_sequence: 9,
        identity: Some(ReceiptIdentity {
            source: OperationIdentitySource::Human,
            epoch: 2,
        }),
    };
    assert_eq!(receipt.code.label(), "lifecycle_changed");
    assert_eq!(
        receipt.identity.expect("an identity was recorded").source,
        OperationIdentitySource::Human
    );
    assert_eq!(receipt.request_fingerprint, request);
}

#[test]
fn every_issuance_domain_is_written_under_one_spelling() {
    assert_eq!(OperationIdentitySource::Model.label(), "model");
    assert_eq!(OperationIdentityAuthority::ProcessLocal.label(), "process_local");
    let identity = BoundOperationIdentity {
        source: OperationIdentitySource::Model,
        epoch: 1,
        authority: OperationIdentityAuthority::Manager,
    };
    assert_eq!(identity.authority.label(), "manager");
}
