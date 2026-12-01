use super::*;

#[test]
fn operation_ids_are_bounded_protocol_keys() {
    assert!(OperationId::new("r-turn").is_ok());
    assert!(OperationId::new("").is_err());
    assert!(OperationId::new("two words").is_err());
    assert!(OperationId::new("x".repeat(MAX_OPERATION_ID_BYTES + 1)).is_err());
}
