use super::is_label_value;

#[test]
fn ordinary_lease_ids_are_label_values() {
    for value in [
        "01J4",
        "lease-a",
        "4f0c2d7e-8b1a-4c3e-9f6d-2a5b7c9e1d03",
        "a.b_c",
        &"a".repeat(63),
    ] {
        assert!(is_label_value(value), "{value}");
    }
}

#[test]
fn values_the_api_server_rejects_are_not() {
    for value in [
        "",
        "_lease",
        "lease-",
        ".lease",
        "lease.",
        "le ase",
        "léase",
        &"a".repeat(64),
    ] {
        assert!(!is_label_value(value), "{value}");
    }
}
