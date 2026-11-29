use std::collections::HashSet;

use super::*;

struct Builtins(&'static [&'static str]);

impl ReservedToolNames for Builtins {
    fn is_reserved(&self, name: &str) -> bool {
        self.0.contains(&name)
    }
}

#[test]
fn session_tool_aliases_survive_replacement_and_cannot_retarget_a_collision() {
    let registry = Registry::new();
    let reserved = Builtins(&[]);

    let first = registry.name("a/b", "c", &reserved).expect("first alias");
    let collision = registry.name("a_b", "c", &reserved).expect("collision alias");
    assert_ne!(first, collision);

    let refreshed = registry.name("a/b", "c", &reserved).expect("refreshed alias");
    assert_eq!(first, refreshed);

    let recovered = registry.name("a_b", "c", &reserved).expect("recovered alias");
    assert_eq!(collision, recovered);
}

#[test]
fn server_name_resolves_from_a_stable_alias() {
    let registry = Registry::new();
    let alias = registry.name("docs", "search", &NoReserved).expect("alias");
    assert_eq!(registry.server_name(&alias).as_deref(), Some("docs"));
}

#[test]
fn reserved_and_claimed_names_are_skipped_when_assigning() {
    let registry = Registry::new();
    let alias = registry
        .name("docs", "search", &Builtins(&["mcp_docs_search"]))
        .expect("numbered alias");
    assert_ne!(alias, "mcp_docs_search");
    assert!(alias.starts_with("mcp_docs_search"));
}

#[test]
fn matches_server_and_identifier_bytes_follow_the_contract() {
    assert!(matches_server("mcp_docs_search", "docs"));
    assert!(is_identifier_byte(b'a'));
    assert!(is_identifier_byte(b'-'));
    assert!(!is_identifier_byte(b' '));
    let _claimed = HashSet::<String>::new();
}
