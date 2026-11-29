use super::{fits_replacing, fits_within};

#[test]
fn a_bounded_field_admits_what_fits_and_nothing_more() {
    assert!(fits_within(4095, 1, 4096));
    assert!(!fits_within(4095, 2, 4096));
    assert!(!fits_within(5000, 0, 4096));
    assert!(fits_replacing(4094, 8, 10, 4096));
    assert!(!fits_replacing(4094, 8, 11, 4096));
}

#[test]
fn replacing_more_than_there_is_admits_nothing() {
    assert!(!fits_replacing(4, 8, 0, 4096));
}
