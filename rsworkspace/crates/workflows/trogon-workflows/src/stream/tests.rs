use super::{AckKind, terminal_claim_error, terminal_decode_error};

#[test]
fn reports_permanently_rejected_delivery_without_payload() {
    let mut output = Vec::new();
    assert!(matches!(
        terminal_decode_error(&mut output, "delivery-1"),
        AckKind::Term
    ));
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "terminating invalid workflow delivery delivery-1: connector rejected delivery\n"
    );
}

#[test]
fn reports_malformed_claim_without_payload() {
    let mut output = Vec::new();
    assert!(matches!(terminal_claim_error(&mut output, "delivery-2"), AckKind::Term));
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "terminating invalid workflow delivery delivery-2: malformed claim check\n"
    );
}
