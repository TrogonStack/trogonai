use super::*;

fn tree(root: &str) -> DirectoryTreePattern {
    DirectoryTreePattern::for_directory(root)
}

#[test]
fn a_tree_pattern_read_back_names_the_directory_it_was_built_from() {
    let built = tree("/repo/src");
    let parsed = DirectoryTreePattern::parse(&GlobPattern::from(&built))
        .expect("a pattern this type wrote is a pattern it can read");
    assert_eq!(parsed, built);
    assert_eq!(parsed.root(), Path::new("/repo/src"));
}

#[test]
fn a_pattern_that_does_not_cover_a_tree_is_not_read_as_one() {
    assert_eq!(DirectoryTreePattern::parse(&GlobPattern::new("/repo/*")), None);
    assert_eq!(DirectoryTreePattern::parse(&GlobPattern::new("*")), None);
    assert_eq!(DirectoryTreePattern::parse(&GlobPattern::new("/repo")), None);
}

#[test]
fn a_bare_tree_pattern_names_the_filesystem_root_rather_than_nothing() {
    let parsed = DirectoryTreePattern::parse(&GlobPattern::new("/**")).expect("/** covers a tree");
    assert_eq!(parsed.root(), Path::new("/"));
    assert_eq!(parsed.to_string(), "/**");
}

#[test]
fn a_broader_tree_covers_a_narrower_one_and_not_the_other_way_round() {
    assert!(tree("/repo").contains(&tree("/repo/src")));
    assert!(tree("/repo").contains(&tree("/repo")));
    assert!(!tree("/repo/src").contains(&tree("/repo")));
}

#[test]
fn a_directory_whose_name_merely_starts_the_same_is_not_covered() {
    assert!(!tree("/repo").contains(&tree("/repository")));
}

#[test]
fn a_root_that_is_itself_a_glob_is_not_offered_as_a_literal_path() {
    assert_eq!(tree("/repo/*/src").literal_root(), None);
    assert_eq!(tree("/repo/sr?").literal_root(), None);
    assert_eq!(tree("/repo/src").literal_root(), Some(Path::new("/repo/src")));
}

fn matches(pattern: &str, candidate: &str) -> bool {
    GlobPattern::new(pattern).matches(candidate)
}

#[test]
fn a_literal_pattern_matches_only_itself() {
    assert!(matches("read", "read"));
    assert!(!matches("read", "reads"));
    assert!(!matches("read", "rea"));
    assert!(matches("", ""));
    assert!(!matches("", "x"));
}

#[test]
fn a_star_spans_any_run_and_a_question_mark_spans_exactly_one() {
    assert!(matches("*", ""));
    assert!(matches("*", "anything"));
    assert!(matches("src/*.rs", "src/main.rs"));
    assert!(matches("a*b*c", "axxbyyc"));
    assert!(!matches("a*b*c", "axxbyy"));
    assert!(matches("?", "a"));
    assert!(!matches("?", ""));
    assert!(!matches("a?c", "ac"));
}

#[test]
fn a_directory_tree_pattern_covers_the_directory_itself() {
    assert!(matches("/work/src/**", "/work/src"));
    assert!(matches("/work/src/**", "/work/src/a/b.rs"));
    assert!(
        !matches("/work/src/**", "/work/srcs/a.rs"),
        "a prefix that is not a path boundary is a different directory"
    );
    assert!(matches("/**", "/anything"));
    assert!(!matches("/**", "relative/path"));
}

#[test]
fn only_a_run_of_stars_is_global() {
    assert!(GlobPattern::new("*").is_global());
    assert!(GlobPattern::new("**").is_global());
    assert!(!GlobPattern::new("").is_global());
    assert!(!GlobPattern::new("/**").is_global());
    assert!(!GlobPattern::new("*.rs").is_global());
}

/// The glob language by its definition: every way to split the candidate
/// across the stars is tried.
fn glob_by_definition(pattern: &[u8], candidate: &[u8]) -> bool {
    match (pattern.split_first(), candidate.split_first()) {
        (None, None) => true,
        (None, Some(_)) => false,
        (Some((b'*', rest)), _) => {
            glob_by_definition(rest, candidate)
                || candidate
                    .split_first()
                    .is_some_and(|(_, tail)| glob_by_definition(pattern, tail))
        }
        (Some(_), None) => false,
        (Some((b'?', rest)), Some((_, tail))) => glob_by_definition(rest, tail),
        (Some((byte, rest)), Some((head, tail))) => byte == head && glob_by_definition(rest, tail),
    }
}

fn every_word(alphabet: &[u8], max_len: usize) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut frontier = vec![String::new()];
    for _ in 0..max_len {
        frontier = frontier
            .iter()
            .flat_map(|word| {
                alphabet.iter().map(move |byte| {
                    let mut next = word.clone();
                    next.push(char::from(*byte));
                    next
                })
            })
            .collect();
        words.extend(frontier.iter().cloned());
    }
    words
}

#[test]
fn the_single_pass_matcher_decides_the_same_language_as_the_definition() {
    let candidates = every_word(b"ab", 5);
    let mut disagreements = Vec::new();
    for pattern in every_word(b"ab*?", 4) {
        let glob = GlobPattern::new(pattern.as_str());
        for candidate in &candidates {
            let expected = glob_by_definition(pattern.as_bytes(), candidate.as_bytes());
            if glob.matches_glob(candidate) != expected {
                disagreements.push((pattern.clone(), candidate.clone(), expected));
            }
        }
    }
    assert!(
        disagreements.is_empty(),
        "the matcher and the definition part ways on (pattern, candidate, expected) {:?}",
        &disagreements[..disagreements.len().min(5)]
    );
}

#[test]
fn a_pattern_dense_with_stars_still_decides_promptly() {
    // Reaching the assertion at all is the test.
    let pattern = GlobPattern::new("*a".repeat(24));
    let mut near_miss = "a".repeat(200);
    near_miss.push('b');
    assert!(!pattern.matches(&near_miss));
    assert!(pattern.matches(&"a".repeat(200)));
}
