use super::*;

#[test]
fn only_explicit_terminal_references_use_the_granted_sandbox_lease() {
    let lease = LeaseId::new("owned");
    assert_eq!(terminal_reference(Some(&lease), "term-1"), "term-1");
    assert_eq!(
        terminal_reference(Some(&lease), "sandbox-terminal:term-1"),
        "sandbox-terminal:owned:term-1"
    );
    assert_eq!(
        terminal_reference(Some(&lease), "sandbox-terminal:other:term-1"),
        "Invalid sandbox terminal"
    );
    assert_eq!(
        terminal_reference(None, "sandbox-terminal:owned:term-1"),
        "sandbox-terminal:owned:term-1"
    );
}
