use super::*;

#[test]
fn a_transaction_that_does_not_parse_or_validate_is_isolated_not_propagated() {
    assert_eq!(
        classify_close_recovery_error(CloseRecoveryFault::InvalidCloseTransaction),
        CloseRecoveryErrorClass::Isolate
    );
    assert_eq!(
        classify_close_recovery_error(CloseRecoveryFault::StreamTooLong),
        CloseRecoveryErrorClass::Isolate
    );
}

#[test]
fn any_other_fault_propagates() {
    assert_eq!(
        classify_close_recovery_error(CloseRecoveryFault::Other),
        CloseRecoveryErrorClass::Propagate
    );
}
