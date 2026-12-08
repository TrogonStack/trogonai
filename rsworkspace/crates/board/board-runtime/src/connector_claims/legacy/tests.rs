use super::*;

#[test]
fn deployed_inverse_claims_preserve_both_endpoints_and_owner() -> Result<()> {
    for bytes in [
        include_bytes!("../fixtures/connector.location_claimed.json").as_slice(),
        include_bytes!("../fixtures/connector.group_message_linked.json").as_slice(),
    ] {
        let claim: InverseClaim = serde_json::from_slice(bytes)?;
        assert_eq!(claim.board, "brd-01jd0000000000000000000050");
        assert_eq!(claim.owner.as_str(), "connector");
        assert_eq!(claim.key, "delivery".to_owned().try_into()?);
        assert_eq!(claim.external_thread, "delivery:destination");
        assert_eq!(claim.external_message.as_deref(), Some("external"));
        assert_eq!(claim.root, "thr-01jd0000000000000000000050");
        assert_eq!(claim.message.as_deref(), Some("msg-01jd0000000000000000000051"));
    }
    Ok(())
}
