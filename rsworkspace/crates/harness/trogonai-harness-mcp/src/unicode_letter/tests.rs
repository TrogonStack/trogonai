use super::*;

#[test]
fn representative_scripts_are_letters() {
    for character in ['A', 'z', '\u{b5}', '\u{df}', '\u{3c0}', '\u{754c}', '\u{5d0}'] {
        assert!(contains(character as u32), "{character}");
    }
}

#[test]
fn digits_and_punctuation_are_not_letters() {
    for character in ['1', '!', ' ', '\u{0}', '\u{10ffff}'] {
        assert!(!contains(character as u32), "{character}");
    }
}

#[test]
fn the_table_is_sorted_and_disjoint() {
    for window in RANGES.windows(2) {
        assert!(window[0].0 <= window[0].1);
        assert!(window[0].1 < window[1].0);
    }
}

#[test]
fn every_boundary_of_every_range_is_a_letter() {
    for (first, last) in RANGES {
        assert!(contains(first));
        assert!(contains(last));
    }
}
