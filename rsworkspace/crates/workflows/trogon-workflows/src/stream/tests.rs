use crate::activation::{Connector, Envelope};
use anyhow::{Context, Result};

use super::{AckKind, decode_delivery, terminal_claim_error};

#[test]
fn reports_permanently_rejected_delivery_without_payload() -> Result<()> {
    let body = br#"{"source": "tracker.issue", "id": "delivery-1", "payload": {}, "approval": "fixture-private-text"}"#;
    let headers = async_nats::HeaderMap::new();
    let error = Envelope
        .decode("delivery-1", &headers, body)
        .err()
        .context("invalid envelope was accepted")?;
    assert!(error.to_string().contains("fixture-private-text"));

    let mut output = Vec::new();
    assert!(matches!(
        decode_delivery(
            &Envelope,
            "delivery-1",
            &headers,
            body,
            &mut |_| anyhow::bail!("invalid envelope reached the handler"),
            &mut output,
        )?,
        AckKind::Term
    ));
    assert_eq!(
        String::from_utf8(output)?,
        "terminating invalid workflow delivery delivery-1: connector rejected delivery\n"
    );
    Ok(())
}

#[test]
fn reports_malformed_claim_without_payload() -> Result<()> {
    let mut output = Vec::new();
    assert!(matches!(terminal_claim_error(&mut output, "delivery-2"), AckKind::Term));
    assert_eq!(
        String::from_utf8(output)?,
        "terminating invalid workflow delivery delivery-2: malformed claim check\n"
    );
    Ok(())
}
