use super::*;

#[test]
fn splits_a_versioned_name() {
    let name = InterfaceName::parse("wasi:cli/stdout@0.3.0").expect("parses");
    assert_eq!(name.namespace, "wasi");
    assert_eq!(name.package, "cli");
    assert_eq!(name.interface, "stdout");
    assert_eq!(name.major_minor(), Some(("0", "3")));
}

#[test]
fn splits_a_release_candidate_version() {
    let name = InterfaceName::parse("wasi:cli/stdout@0.3.0-rc-2026-01-06").expect("parses");
    assert_eq!(name.major_minor(), Some(("0", "3")));
}

#[test]
fn an_unversioned_name_has_no_major_minor() {
    let name = InterfaceName::parse("wasi:cli/stdout").expect("parses");
    assert_eq!(name.version, None);
    assert_eq!(name.major_minor(), None);
}

#[test]
fn rejects_names_without_an_interface() {
    assert!(InterfaceName::parse("kebab-name").is_none());
    assert!(InterfaceName::parse("wasi:cli").is_none());
    assert!(InterfaceName::parse(":a/b").is_none());
}
