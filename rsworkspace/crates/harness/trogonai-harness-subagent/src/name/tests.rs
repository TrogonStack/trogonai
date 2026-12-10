use trogonai_harness_types::OperationSource;

use super::*;
use trogonai_harness_types::OperationSource;

#[test]
fn a_name_that_ends_early_everywhere_it_is_written_is_not_a_name() {
    assert_eq!(SubagentName::new("reviewer\0rest"), Err(ValidationError::InvalidName));
    assert_eq!(SubagentName::new(""), Err(ValidationError::InvalidName));
    assert_eq!(
        SubagentName::new("n".repeat(MAX_NAME_BYTES + 1)),
        Err(ValidationError::InvalidName)
    );
    assert!(SubagentName::new("n".repeat(MAX_NAME_BYTES)).is_ok());
}

#[test]
fn a_name_may_carry_anything_else_a_person_can_type() {
    let name = SubagentName::new(" reviewer \u{1f600}\ttwo ").expect("a name is text");
    assert_eq!(name.as_str(), " reviewer \u{1f600}\ttwo ");
    assert_eq!(name.to_string(), " reviewer \u{1f600}\ttwo ");
    assert_eq!(name.into_string(), " reviewer \u{1f600}\ttwo ");
}

#[test]
fn an_operation_id_refuses_every_space_not_only_the_nul() {
    for raw in ["", "a b", "a\tb", "a\nb", "a\u{7f}b"] {
        assert_eq!(OperationId::new(raw), Err(ValidationError::InvalidOperationId));
    }
    let id = OperationId::new("op-1").expect("an id is text");
    assert_eq!(id.to_string(), "op-1");
    assert_eq!(id.as_str(), "op-1");
    assert_eq!(id.into_string(), "op-1");
    assert!(OperationId::new("o".repeat(MAX_OPERATION_ID_BYTES)).is_ok());
    assert_eq!(
        OperationId::new("o".repeat(MAX_OPERATION_ID_BYTES + 1)),
        Err(ValidationError::InvalidOperationId)
    );
}

#[test]
fn an_issued_or_digested_operation_id_is_one_the_checked_constructor_accepts() {
    let longest = BoundOperationId::issued("call", OperationSource::Human, u64::MAX);
    let issued = OperationId::issued(&longest);
    assert_eq!(OperationId::new(issued.as_str()), Ok(issued));

    let digested = OperationId::of_digest(ContentHash::of(b"call"));
    assert_eq!(OperationId::new(digested.as_str()), Ok(digested));
}
