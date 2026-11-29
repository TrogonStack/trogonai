use super::*;

fn matches(pattern: &str, candidate: &str) -> bool {
    PathGlob::compile(pattern)
        .expect("static pattern")
        .matches_path(candidate)
}

#[test]
fn a_pattern_naming_no_directory_finds_the_file_at_any_depth() {
    assert!(matches("*.zig", "src/main.zig"));
    assert!(matches("**/*.zig", "main.zig"));
    assert!(matches("**/*.zig", "src/core/main.zig"));
}

#[test]
fn a_single_star_does_not_reach_into_a_subdirectory() {
    assert!(matches("src/*.zig", "src/main.zig"));
    assert!(
        !matches("src/*.zig", "src/core/main.zig"),
        "a star names one segment, so a nested file is a different question"
    );
    assert!(!matches("src/*.zig", "lib/src/main.zig"));
}

#[test]
fn a_globstar_stands_for_no_directories_as_readily_as_for_many() {
    assert!(matches("**", ""));
    assert!(matches("src/**", "src"));
    assert!(matches("src/**", "src/core/main.zig"));
    assert!(matches("src/**/main.zig", "src/main.zig"));
    assert!(matches("src/**/main.zig", "src/core/nested/main.zig"));
    assert!(!matches("src/**/main.zig", "lib/src/core/main.zig"));
}

#[test]
fn a_trailing_separator_names_the_directory_itself() {
    assert!(matches("src/", "src"));
}

#[test]
fn a_path_and_a_pattern_are_split_by_the_same_rule() {
    assert!(
        !matches("src/**", "/src/main.zig"),
        "a leading separator is a segment, so an absolute path is not the relative one"
    );
    assert!(matches("/src/**", "/src/main.zig"));
    assert!(
        !matches("a/b", "a//b"),
        "an interior empty segment is kept on both sides, or the two stop agreeing"
    );
    assert!(matches("a//b", "a//b"));
}

#[test]
fn a_question_mark_stands_for_exactly_one_character() {
    assert!(matches("file?.zig", "dir/file1.zig"));
    assert!(!matches("file?.zig", "dir/file12.zig"));
}

#[test]
fn a_backslash_is_a_character_and_not_an_escape() {
    assert!(matches("foo\\bar.txt", "src/foo\\bar.txt"));
    assert!(matches("dir\\*.zig", "dir\\main.zig"));
    assert!(
        !matches("dir\\*.zig", "dir/main.zig"),
        "treating it as an escape would silently widen every pattern a user wrote for a literal"
    );
}

#[test]
fn a_segmented_pattern_is_never_matched_against_a_bare_name() {
    let pattern = PathGlob::compile("src/main.zig").expect("static pattern");

    assert!(!pattern.matches_basename("main.zig"));
    assert!(pattern.is_segmented());
}

#[test]
fn a_pattern_dense_with_stars_still_decides_promptly() {
    let consecutive = format!("{}z", "*".repeat(1024));
    let separated = format!("{}z", "*a".repeat(512));
    let candidate = "a".repeat(1024);

    assert!(!matches(&consecutive, &candidate));
    assert!(!matches(&separated, &candidate));
}

#[test]
fn a_pattern_past_the_length_limit_is_refused_rather_than_compiled() {
    let accepted = "a".repeat(MAX_PATTERN_BYTES);
    assert!(matches(&accepted, &accepted));

    assert_eq!(
        PathGlob::compile("a".repeat(MAX_PATTERN_BYTES + 1)),
        Err(GlobError::PatternTooLong(MAX_PATTERN_BYTES + 1))
    );
}
