//! Unit tests for the `ask::final_verification` module.

use super::*;

#[test]
fn launch_policy_preserves_document_identity_and_strict_contract_validation() {
    let ordinary = r#"{"goal":"g","checks":[{"id":"a","run":["true"]}]}"#;
    let parsed = LaunchContract::parse(ordinary).unwrap();
    assert_eq!(parsed.terms, TaskContract::from_json(ordinary).unwrap());
    assert!(!parsed.verify_on_step_limit);

    let opted_in = ordinary.replacen('{', r#"{"verify_on_step_limit":true,"#, 1);
    let parsed = LaunchContract::parse(&opted_in).unwrap();
    let hash = ContentHash::of(opted_in.as_bytes()).to_string();
    assert_eq!(parsed.terms.id().as_str(), format!("contract-{}", &hash[..12]));
    assert!(parsed.verify_on_step_limit);
    for invalid in [
        opted_in.replace(":true", ":null"),
        opted_in.replace(":true", r#":"true""#),
        opted_in.replace(":true", r#":false,"verify_on_step_limit":true"#),
        opted_in.replace(r#""a""#, r#""a","id":"b""#),
        opted_in.replace(":true", r#":true,"unknown":false"#),
    ] {
        assert!(LaunchContract::parse(&invalid).is_err(), "{invalid}");
    }
}
