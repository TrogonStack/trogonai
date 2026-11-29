use super::*;

#[test]
fn a_double_star_matches_any_depth_including_none() {
    assert!(matches("tests/**", "tests/a.rs"));
    assert!(matches("tests/**", "tests/deep/er/a.rs"));
    assert!(matches("**/*.snap", "a.snap"));
    assert!(matches("**/*.snap", "x/y/a.snap"));
    assert!(!matches("tests/**", "src/a.rs"));
}

#[test]
fn a_single_star_stays_within_its_segment() {
    assert!(matches("tests/*.rs", "tests/a.rs"));
    assert!(!matches("tests/*.rs", "tests/deep/a.rs"));
    assert!(matches("t?sts/a.rs", "tests/a.rs"));
    assert!(!matches("t?sts/a.rs", "tsts/a.rs"));
}

#[test]
fn a_literal_pattern_matches_only_itself() {
    assert!(is_literal("Cargo.lock"));
    assert!(matches("Cargo.lock", "Cargo.lock"));
    assert!(!matches("Cargo.lock", "sub/Cargo.lock"));
}

#[test]
fn the_literal_prefix_is_where_a_walk_starts() {
    assert_eq!(literal_prefix("tests/acceptance/**/*.rs"), ["tests", "acceptance"]);
    assert!(literal_prefix("**/*.snap").is_empty());
}
