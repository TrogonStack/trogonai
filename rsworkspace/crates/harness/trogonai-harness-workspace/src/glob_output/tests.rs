use super::*;

#[test]
fn static_base_splits_at_the_first_wildcard() {
    let split = split_static_base("src/**/*.rs");
    assert_eq!(split.base, "src");
    assert_eq!(split.pattern, "**/*.rs");
}

#[test]
fn static_base_keeps_a_rooted_prefix() {
    let split = split_static_base("/*.rs");
    assert_eq!(split.base, "/");
    assert_eq!(split.pattern, "*.rs");
}

#[test]
fn static_base_of_a_bare_name_has_no_base() {
    let split = split_static_base("*.rs");
    assert_eq!(split.base, "");
    assert_eq!(split.pattern, "*.rs");
}

#[test]
fn static_base_of_a_literal_path_splits_on_the_last_separator() {
    let split = split_static_base("src/main.rs");
    assert_eq!(split.base, "src");
    assert_eq!(split.pattern, "main.rs");
}

#[test]
fn static_base_of_a_literal_name_has_no_base() {
    let split = split_static_base("main.rs");
    assert_eq!(split.base, "");
    assert_eq!(split.pattern, "main.rs");
}

#[test]
fn joining_a_root_relative_child_skips_the_current_directory() {
    assert_eq!(join_relative(".", "a.rs"), "a.rs");
    assert_eq!(join_relative("", "a.rs"), "a.rs");
    assert_eq!(join_relative("src", "a.rs"), "src/a.rs");
}

#[test]
fn overlong_note_is_singular_for_one() {
    let notes = CandidateNotes {
        skipped_overlong: 1,
        ..CandidateNotes::none()
    };
    assert_eq!(notes.text(), "... skipped 1 overlong candidate path\n");
}

#[test]
fn a_truncated_listing_says_how_many_it_kept() {
    let body = render_glob_matches("*.rs", &["a.rs".to_owned()], true, "");
    assert_eq!(
        body,
        "[glob] 1 matches for *.rs\n - a.rs\n... truncated to first 1 matches\n"
    );
}

#[test]
fn a_count_of_a_partial_candidate_set_is_qualified() {
    assert_eq!(
        render_glob_count("*.rs", 3, "... note\n", true),
        "... note\n[glob] count 3 matches for *.rs (acquired subset)\n"
    );
}

#[test]
fn no_match_is_said_in_words() {
    assert_eq!(
        render_glob_matches("*.zig", &[], false, ""),
        "[glob] no matches for *.zig\n"
    );
}
