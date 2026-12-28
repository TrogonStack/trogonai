use super::*;
use trogonai_proto::peers::v1alpha1 as peer;

#[test]
fn private_input_is_bounded_and_retries_preserve_bytes() -> Result<()> {
    let command = Operation::Send {
        to: "a".repeat(64),
        request_id: "checkout-1".into(),
    };
    for bytes in [vec![], vec![0xff], vec![b'x'; MAX_MESSAGE_BYTES + 1]] {
        assert!(read_assignment(&command, bytes.as_slice()).is_err());
    }
    let request = read_assignment(&command, "review\n".as_bytes())?.ok_or_else(|| anyhow!("assignment"))?;
    assert_eq!(request.text.as_deref(), Some("review\n"));
    assert_eq!(request.idempotency_key.as_deref(), Some("checkout-1"));
    assert!(!request.attachment_ref.is_set());
    Ok(())
}

#[test]
fn discovery_preserves_the_cursor_without_exposing_attachment_details() -> Result<()> {
    let id = "a".repeat(64);
    let page = discover::project(peer::RosterResponse {
        peers: vec![peer::PeerPresence {
            peer_id: Some(id.clone()),
            display_name: Some("remy".into()),
            availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
            ..Default::default()
        }],
        next_page_token: Some(id.clone()),
    })?;
    assert_eq!(page["next_page_token"], id);
    assert_eq!(page["peers"][0]["peer_id"], id);
    assert_eq!(page["peers"][0]["display_name"], "remy");
    assert_eq!(page["peers"][0]["availability"], "busy");
    assert_eq!(page["peers"][0]["delivery_capability"], "on_user_prompt");
    assert_eq!(page["peers"][0].as_object().map(|row| row.len()), Some(4));
    assert!(discover::project(peer::RosterResponse::default())?["next_page_token"].is_null());
    Ok(())
}
