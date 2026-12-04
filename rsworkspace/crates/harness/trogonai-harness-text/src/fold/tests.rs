use super::*;

#[test]
fn representative_c_and_s_mappings_fold() {
    assert_eq!(fold('A'), 'a');
    assert_eq!(fold('\u{00C4}'), '\u{00E4}');
    assert_eq!(fold('\u{03A3}'), '\u{03C3}');
    assert_eq!(fold('\u{03C2}'), '\u{03C3}', "final sigma folds like sigma");
    assert_eq!(fold('\u{212A}'), 'k', "kelvin sign folds to a plain k");
}

#[test]
fn a_mapping_that_would_change_the_length_is_left_alone() {
    assert_eq!(fold('\u{00DF}'), '\u{00DF}', "sharp s does not become ss");
}

#[test]
fn a_mapping_that_depends_on_a_locale_is_left_alone() {
    assert_eq!(fold('\u{0130}'), '\u{0130}', "dotted capital i is Turkic");
}

#[test]
fn a_character_nothing_folds_is_answered_unchanged() {
    assert_eq!(fold('\u{4E2D}'), '\u{4E2D}');
    assert_eq!(fold('7'), '7');
}

#[test]
fn the_table_is_sorted_by_source_so_the_lookup_can_bisect_it() {
    assert!(
        MAPPINGS.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "an out-of-order entry would be silently unfindable"
    );
}

#[test]
fn every_mapping_in_the_table_is_reachable_and_names_a_real_character() {
    for &(from, to) in MAPPINGS {
        let source = char::from_u32(from).expect("a table source");
        let folded = char::from_u32(to).expect("a table target");
        assert_eq!(fold(source), folded);
    }
}

#[test]
fn folding_is_how_a_case_insensitive_comparison_is_made() {
    assert!(eq_ignore_case('\u{03A3}', '\u{03C2}'));
    assert!(eq_ignore_case('K', 'k'));
    assert!(!eq_ignore_case('a', 'b'));
}
