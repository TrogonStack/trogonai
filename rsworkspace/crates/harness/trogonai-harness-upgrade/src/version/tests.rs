use super::*;

#[test]
fn a_release_written_with_the_letter_in_front_of_it_is_the_same_release() {
    assert_eq!(Version::parse("v0.3.62").expect("a version").as_str(), "0.3.62");
    assert!(versions_equal("v0.3.62", "0.3.62"));
}

#[test]
fn text_that_is_not_three_numbers_is_not_a_version() {
    for raw in ["0.3", "0.3.62.1", "", "0..1", "0.3.x", "0.3.-1", "v"] {
        assert_eq!(Version::parse(raw), Err(InvalidVersionError), "accepted {raw:?}");
    }
}

#[test]
fn a_number_too_large_to_be_a_version_part_is_not_one() {
    assert_eq!(Version::parse("0.0.4294967296"), Err(InvalidVersionError));
    assert!(Version::parse("0.0.4294967295").is_ok());
}

#[test]
fn a_version_longer_than_a_version_may_be_is_refused_before_it_is_read() {
    let long = format!("0.0.{}", "0".repeat(MAX_VERSION_BYTES));
    assert_eq!(Version::parse(&long), Err(InvalidVersionError));
}

#[test]
fn releases_are_ordered_by_what_the_numbers_mean_and_not_by_how_they_read() {
    assert_eq!(compare_versions("0.3.62", "0.3.9"), Ordering::Greater);
    assert_eq!(compare_versions("0.10.0", "0.9.9"), Ordering::Greater);
    assert_eq!(compare_versions("1.0.0", "0.99.99"), Ordering::Greater);
    assert_eq!(compare_versions("0.3.62", "v0.3.62"), Ordering::Equal);
}

#[test]
fn a_build_stamped_with_something_that_is_not_a_version_still_compares() {
    assert_eq!(compare_versions("unknown", "0.0.1"), Ordering::Less);
    assert_eq!(compare_versions("0.3", "0.3.0"), Ordering::Equal);
}

#[test]
fn two_versions_that_read_differently_are_different_versions_even_where_they_count_the_same() {
    assert!(!versions_equal("0.04.5", "0.4.5"));
    assert_eq!(compare_versions("0.04.5", "0.4.5"), Ordering::Equal);
}
