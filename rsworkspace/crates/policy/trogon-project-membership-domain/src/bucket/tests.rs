use super::*;

#[test]
fn key_is_hex_project_dot_hex_principal() {
    assert_eq!(membership_key_for("a.>", "é"), "612e3e.c3a9");
    let project = ProjectId::parse("p1").unwrap();
    let principal = PrincipalId::parse("alice").unwrap();
    assert_eq!(membership_key(&project, &principal), "7031.616c696365");
}

#[test]
fn dotted_ids_do_not_collide() {
    assert_ne!(membership_key_for("a.b", "c"), membership_key_for("a", "b.c"));
}

#[test]
fn only_exact_role_texts_parse() {
    assert_eq!(
        ProjectRole::from_bucket_value(b"administrator"),
        Some(ProjectRole::Administrator)
    );
    assert_eq!(ProjectRole::from_bucket_value(b"member"), Some(ProjectRole::Member));
    for bad in [&b""[..], b"Administrator", b"admin", b"member ", b"owner"] {
        assert_eq!(ProjectRole::from_bucket_value(bad), None);
    }
}
