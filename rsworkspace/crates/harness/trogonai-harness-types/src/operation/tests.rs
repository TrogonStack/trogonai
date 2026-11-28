use super::*;

fn issued() -> BoundOperationId {
    BoundOperationId::issued("q-call", OperationSource::Model, 7)
}

#[test]
fn an_issued_identity_reads_back_as_what_was_issued() {
    let rendered = issued().to_string();
    let parsed = BoundOperationId::parse(&rendered).expect("an identity trogonai just wrote");

    assert_eq!(parsed, issued());
    assert_eq!(parsed.source(), OperationSource::Model);
    assert_eq!(parsed.authority(), OperationAuthority::Manager);
    assert_eq!(parsed.epoch(), 7);
    assert!(rendered.starts_with("trogonaiop:2:m:7:"));
}

#[test]
fn the_identifier_itself_is_not_in_the_identity() {
    let rendered = issued().to_string();

    assert!(!rendered.contains("q-call"));
    assert_eq!(issued().digest().len(), OPERATION_DIGEST_CHARS);
}

#[test]
fn an_identity_is_bound_to_the_one_invocation_that_raised_it() {
    assert!(issued().matches_invocation("q-call"));
    assert!(!issued().matches_invocation("z-call"));
}

#[test]
fn an_older_identity_without_the_manager_marker_still_reads() {
    let digest = invocation_digest("q-call");
    let parsed = BoundOperationId::parse(&format!("trogonaiop:h:3:{digest}"))
        .expect("the spelling a session file may already hold");

    assert_eq!(parsed.authority(), OperationAuthority::ProcessLocal);
    assert_eq!(parsed.source(), OperationSource::Human);
    assert_eq!(parsed.to_string(), format!("trogonaiop:h:3:{digest}"));
}

#[test]
fn nobody_but_the_manager_can_prove_an_invocation_ran() {
    let digest = invocation_digest("q-call");
    let parsed = BoundOperationId::parse(&format!("trogonaiop:m:3:{digest}")).expect("a process-local id");

    assert!(!parsed.matches_invocation("q-call"));
}

#[test]
fn what_is_not_the_format_is_refused() {
    let digest = invocation_digest("q-call");
    for refused in [
        String::new(),
        "trogonaiop".to_owned(),
        format!("op:2:m:1:{digest}"),
        format!("trogonaiop:2:x:1:{digest}"),
        format!("trogonaiop:2:m::{digest}"),
        format!("trogonaiop:2:m:01:{digest}"),
        format!("trogonaiop:2:m:1:{}", &digest[..63]),
        format!("trogonaiop:2:m:1:{}", digest.to_uppercase()),
        format!("trogonaiop:2:m:1:{digest}:extra"),
        format!("trogonaiop:2:m:99999999999999999999:{digest}"),
    ] {
        assert!(
            BoundOperationId::parse(&refused).is_none(),
            "{refused} is not an operation identity"
        );
    }
}

#[test]
fn a_zero_epoch_parses_and_is_left_for_the_caller_to_judge() {
    let digest = invocation_digest("q-call");
    let parsed =
        BoundOperationId::parse(&format!("trogonaiop:2:m:0:{digest}")).expect("zero is a number the format can write");

    assert_eq!(parsed.epoch(), 0);
}
