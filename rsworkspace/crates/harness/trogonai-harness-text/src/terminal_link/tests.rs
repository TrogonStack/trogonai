use super::*;

#[test]
fn eligibility_does_not_rewrite_the_authoritative_target() {
    let target = "http://127.0.0.1:3210/authorize?state=a%20b&x=1#y";
    assert_eq!(WebLinkTarget::new(target).unwrap().as_str(), target);
    for invalid in [
        "",
        "https://h/a b",
        "https://h/\x1b\\evil",
        "https://h/\x07",
        "https://h/\u{009b}",
        "https://h/é",
        "https://h/\x7f",
        "javascript:alert(1)",
        "https://",
    ] {
        assert!(WebLinkTarget::new(invalid).is_none(), "{invalid:?}");
        let fallback = browser_action(invalid, "Open", 80);
        assert!(!fallback.contains(['\x1b', '\x07', '\u{009b}']));
        assert_eq!(fallback, safe_text(invalid));
    }
    assert_eq!(browser_action(target, "Open sign-in", 3), target);
}
