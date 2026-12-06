use super::*;

#[test]
fn a_clean_name_is_kept_verbatim() {
    assert_eq!(WorkloadName::for_attempt("abc123", "2").as_str(), "lease-abc123-a2");
}

#[test]
fn an_unclean_name_is_sanitized_with_a_hash_suffix() {
    let name = WorkloadName::for_attempt("AB_c", "1");
    assert!(name.as_str().starts_with("lease-ab-c-a1-"));
    assert_eq!(name.as_str().len(), "lease-ab-c-a1-".len() + constants::HASH_CHARS);
}

#[test]
fn a_long_name_fits_a_label_and_stays_distinct() {
    let a = WorkloadName::for_attempt(&"x".repeat(80), "1");
    let b = WorkloadName::for_attempt(&format!("{}y", "x".repeat(79)), "1");
    assert!(a.as_str().len() <= DNS_LABEL_MAX);
    assert_ne!(a, b);
    assert!(!a.as_str().ends_with('-') && !a.as_str().starts_with('-'));
}

#[test]
fn sanitized_collisions_are_told_apart_by_the_hash() {
    assert_ne!(
        WorkloadName::for_attempt("a_b", "1"),
        WorkloadName::for_attempt("a.b", "1")
    );
}
