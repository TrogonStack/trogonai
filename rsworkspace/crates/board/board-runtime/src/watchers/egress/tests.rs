use super::*;
#[test]
fn outbound_subjects_stay_in_the_configured_application_namespace() {
    let policy = Egress::new(["board", "app.notifications"], []).unwrap();
    assert!(policy.permits_subject("app.notifications.ready"));
    assert!(!policy.permits_subject("app.notifications2"));
    assert!(!policy.permits_subject("trogonai.board.v1.events.other.thread.id"));
    assert!(!policy.permits_subject("$SYS.REQ"));
}
#[test]
fn requires_routable_addresses_by_default() {
    for addr in [
        "0.0.0.0",
        "127.0.0.1",
        "10.2.3.4",
        "169.254.169.254",
        "100.64.0.1",
        "::1",
        "::ffff:127.0.0.1",
        "fe80::1",
        "fd00::5",
        "2002:7f00:1::",
    ] {
        assert!(!public_ip(addr.parse().unwrap()));
    }
    assert!(public_ip("1.1.1.1".parse().unwrap()));
    assert!(public_ip("2606:4700:4700::1111".parse().unwrap()));
}
