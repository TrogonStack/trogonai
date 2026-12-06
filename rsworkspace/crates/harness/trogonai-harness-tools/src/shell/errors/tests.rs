use super::*;

#[test]
fn unavailable_matches_the_contract_envelope() {
    assert_eq!(
        unavailable(),
        r#"{"error":{"tool":"shell","code":"unavailable","retryable":false}}"#
    );
}
