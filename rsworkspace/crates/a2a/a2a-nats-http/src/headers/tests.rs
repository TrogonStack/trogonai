use super::*;

#[test]
fn major_minor_drops_the_patch_and_reads_a_bare_major_as_dot_zero() {
    assert_eq!(major_minor("1.0").as_deref(), Some("1.0"));
    assert_eq!(major_minor(" 1.0.1 ").as_deref(), Some("1.0"));
    assert_eq!(major_minor("1").as_deref(), Some("1.0"));
    assert_eq!(major_minor("0.3").as_deref(), Some("0.3"));
    assert_eq!(major_minor("v1"), None);
    assert_eq!(major_minor("1.x"), None);
    assert_eq!(major_minor(""), None);
}

#[test]
fn parse_extensions_splits_on_comma_and_ignores_blanks() {
    let exts = parse_extensions("https://a/, ,https://b/,");
    assert_eq!(
        exts.into_iter().collect::<Vec<_>>(),
        vec!["https://a/".to_owned(), "https://b/".to_owned()]
    );
}

#[test]
fn default_config_serves_the_v1_protocol_only() {
    let cfg = SpecNegotiationConfig::default();
    assert_eq!(DEFAULT_A2A_VERSION, "1.0");
    assert_eq!(cfg.supported_versions.iter().collect::<Vec<_>>(), vec!["1.0"]);
    assert!(cfg.supported_extensions.is_empty());
    assert!(cfg.required_extensions.is_empty());
}

#[test]
fn with_version_stores_major_minor() {
    let cfg = SpecNegotiationConfig::new("1.0.1").with_version("0.3");
    assert!(cfg.supported_versions.contains("1.0"));
    assert!(cfg.supported_versions.contains("0.3"));
    assert_eq!(cfg.supported_versions.len(), 2);
}

#[test]
fn with_required_extension_also_supports_it() {
    let cfg = SpecNegotiationConfig::default()
        .with_extension("https://example.com/ext/x")
        .with_required_extension("https://example.com/ext/y");
    assert!(cfg.supported_extensions.contains("https://example.com/ext/x"));
    assert!(cfg.supported_extensions.contains("https://example.com/ext/y"));
    assert_eq!(
        cfg.required_extensions.iter().collect::<Vec<_>>(),
        vec!["https://example.com/ext/y"]
    );
}

#[test]
fn default_config_serves_the_default_version() {
    let config = default_config();
    assert!(config.supported_versions.contains(DEFAULT_A2A_VERSION));
}
