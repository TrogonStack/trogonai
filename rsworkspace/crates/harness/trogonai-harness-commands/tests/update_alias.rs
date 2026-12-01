//! Release updates share the canonical upgrade command and help entry.
use trogonai_harness_commands::{TOP_LEVEL_REGISTRY, TopLevelKind, render_top_level_help};

#[test]
fn update_alias_uses_upgrade_identity_and_is_discoverable() {
    assert_eq!(
        TOP_LEVEL_REGISTRY.kind_from_token("update"),
        Some(TopLevelKind::Upgrade)
    );
    assert_eq!(
        TOP_LEVEL_REGISTRY.kind_from_token("upgrade"),
        Some(TopLevelKind::Upgrade)
    );
    assert_eq!(TOP_LEVEL_REGISTRY.kind_from_token("updates"), None);
    let help = render_top_level_help(TOP_LEVEL_REGISTRY, None, "test");
    assert!(help.contains("upgrade|update"), "{help}");
}
