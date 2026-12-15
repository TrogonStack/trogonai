use super::*;

#[test]
fn reads_only_the_dispatch_auth_refusal() -> Result<(), serde_json::Error> {
    let refusal = DispatchAuthRefusal::new("dispatch is not signed".into());
    let reply = serde_json::to_vec(&refusal)?;

    assert_eq!(DispatchAuthRefusal::from_reply(&reply), Some(refusal));
    for other in [
        &br#"{"error":"something_else","message":"x"}"#[..],
        br#"{"outcome":"cleaned"}"#,
        br#"{"error":"dispatch_auth"}"#,
        b"not json",
    ] {
        assert_eq!(DispatchAuthRefusal::from_reply(other), None);
    }
    Ok(())
}
