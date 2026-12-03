#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use board_domain::{ConnectorKey, ExternalChannel};

#[test]
fn connector_source_values_enforce_exact_canonical_namespaces_and_utf16_limits() {
    let key = ConnectorKey::try_from("acme-slack".to_owned()).expect("a valid connector key");
    assert_eq!(key.as_str(), "acme-slack");
    assert!(ConnectorKey::try_from("x".repeat(64)).is_ok());
    for invalid in [
        "",
        "*",
        "with:namespace",
        "slack/channel",
        "with space",
        &"x".repeat(65),
    ] {
        assert!(ConnectorKey::try_from(invalid.to_owned()).is_err());
    }
    let channel = ExternalChannel::new(&key, "acme-slack:C123".into()).expect("an exact provider channel");
    assert_eq!(channel.as_str(), "acme-slack:C123");
    assert_eq!(channel.key(), "acme-slack");
    let encoded = serde_json::to_string(&channel).unwrap();
    assert_eq!(encoded, r#""acme-slack:C123""#);
    assert_eq!(serde_json::from_str::<ExternalChannel>(&encoded).unwrap(), channel);
    for invalid in [
        "other:C123",
        "acme-slack:",
        "acme-slack:C123:1727.1234",
        "acme-slack:*",
        "acme-slack:C123/*",
        "acme-slack:C123/",
        "acme-slack: C123",
        "acme-slack:C123\n",
    ] {
        assert!(
            ExternalChannel::new(&key, invalid.into()).is_err(),
            "accepted {invalid:?}"
        );
        if !invalid.starts_with("other:") {
            assert!(serde_json::from_str::<ExternalChannel>(&serde_json::to_string(invalid).unwrap()).is_err());
        }
    }
    let short = ConnectorKey::try_from("s".to_owned()).unwrap();
    assert!(ExternalChannel::new(&short, format!("s:{}", "x".repeat(298))).is_ok());
    assert!(ExternalChannel::new(&short, format!("s:{}", "x".repeat(299))).is_err());
    assert!(ExternalChannel::new(&short, format!("s:{}", "😀".repeat(149))).is_ok());
    assert!(ExternalChannel::new(&short, format!("s:{}", "😀".repeat(150))).is_err());
    let github = ConnectorKey::try_from("github".to_owned()).unwrap();
    assert!(ExternalChannel::new(&github, "github:acme/repo".into()).is_ok());
}
