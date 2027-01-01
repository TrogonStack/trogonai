use super::*;

#[test]
fn debug_hides_the_token_and_the_command() {
    let grant = DaytonaSshGrant {
        host: "gateway.test".to_owned(),
        port: 22,
        token: "sbx-1#fixture".to_owned(),
        command: "ssh -p 22 'sbx-1#fixture@gateway.test'".to_owned(),
        expires_at: Some(4_070_908_800),
    };
    let shown = format!("{grant:?}");
    assert!(!shown.contains("fixture"));
    assert!(shown.contains("gateway.test"));
}
