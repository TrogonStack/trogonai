use super::*;

const SENSITIVE: CaseFolding = CaseFolding(false);
const FOLDED: CaseFolding = CaseFolding(true);

fn list(base: &str, contents: &str) -> PatternList {
    PatternList::parse(ListBase::directory(base), contents.as_bytes())
}

#[test]
fn parsing_handles_comments_escapes_trailing_spaces_bom_and_crlf() {
    let parsed = list(
        "",
        "# comment\n\n\\#hash\n\\!bang\ntrail   \nkeep\\ \n!neg\ndir/\n/anchored\n  \n",
    );
    let expected: Vec<&[u8]> = vec![
        b"\\#hash",
        b"\\!bang",
        b"trail",
        b"keep\\ ",
        b"neg",
        b"dir",
        b"/anchored",
    ];
    assert_eq!(parsed.texts(), expected);
    assert!(parsed.patterns[4].negative);
    assert!(parsed.patterns[5].must_be_dir);
    assert!(!parsed.patterns[6].basename_only);

    let crlf = list("", "\u{feff}a.log\r\nb\r\n");
    let expected: Vec<&[u8]> = vec![b"a.log", b"b"];
    assert_eq!(crlf.texts(), expected);
}

#[test]
fn decisions_follow_the_basename_anchoring_and_directory_rules() {
    let lists = [list(
        "",
        "*.log\n/top.txt\nbuild/\ndocs/*.md\na/**/z\n\\#literal\nkeep\\ \n",
    )];
    let cases = [
        ("x.log", false, Decision::Excluded),
        ("deep/er/x.log", false, Decision::Excluded),
        ("top.txt", false, Decision::Excluded),
        ("sub/top.txt", false, Decision::None),
        ("build", true, Decision::Excluded),
        ("build", false, Decision::None),
        ("sub/build", true, Decision::Excluded),
        ("docs/a.md", false, Decision::Excluded),
        ("docs/sub/a.md", false, Decision::None),
        ("a/z", false, Decision::Excluded),
        ("a/b/c/z", false, Decision::Excluded),
        ("#literal", false, Decision::Excluded),
        ("keep ", false, Decision::Excluded),
        ("keep", false, Decision::None),
    ];
    for (path, is_dir, expected) in cases {
        assert_eq!(
            decide(&lists, path, is_dir, SENSITIVE),
            expected,
            "path={path:?} is_dir={is_dir}"
        );
    }
}

#[test]
fn deeper_lists_win_negation_re_includes_and_excluded_parents_stay_excluded() {
    let lists = [
        list("", "*.tmp\nsecret\n"),
        list("", "!keep.tmp\n"),
        list("", "logs/\n*.out\n!important.out\n"),
        list("sub", "!x.tmp\n/only-here\n"),
    ];
    assert_eq!(decide(&lists, "a.tmp", false, SENSITIVE), Decision::Excluded);
    assert_eq!(decide(&lists, "keep.tmp", false, SENSITIVE), Decision::Included);
    assert_eq!(decide(&lists, "sub/x.tmp", false, SENSITIVE), Decision::Included);
    assert_eq!(decide(&lists, "x.tmp", false, SENSITIVE), Decision::Excluded);
    assert_eq!(decide(&lists, "important.out", false, SENSITIVE), Decision::Included);
    assert_eq!(decide(&lists, "sub/only-here", false, SENSITIVE), Decision::Excluded);
    assert_eq!(decide(&lists, "only-here", false, SENSITIVE), Decision::None);

    let reinclude = [list("", "logs/\n!logs/keep.txt\n")];
    assert!(is_path_excluded(&reinclude, "logs/keep.txt", false, SENSITIVE));
    assert!(is_path_excluded(&lists, "logs/a/b.txt", false, SENSITIVE));
    assert!(!is_path_excluded(&lists, "src/a.txt", false, SENSITIVE));
}

#[test]
fn case_folding_applies_to_patterns_and_list_bases() {
    let lists = [list("", "*.LOG\n/Build/\n"), list("Sub", "x\n")];
    assert_eq!(decide(&lists, "a.log", false, FOLDED), Decision::Excluded);
    assert_eq!(decide(&lists, "a.log", false, SENSITIVE), Decision::None);
    assert_eq!(decide(&lists, "build", true, FOLDED), Decision::Excluded);
    assert_eq!(decide(&lists, "sub/x", false, FOLDED), Decision::Excluded);
    assert_eq!(decide(&lists, "sub/x", false, SENSITIVE), Decision::None);
}

#[test]
fn the_literal_prefix_split_before_double_asterisks_is_kept() {
    let lists = [list("", "a**/b\nfoo/**\n")];
    assert_eq!(decide(&lists, "a/x/b", false, SENSITIVE), Decision::Excluded);
    assert_eq!(decide(&lists, "ax/b", false, SENSITIVE), Decision::Excluded);
    assert_eq!(decide(&lists, "foo/x/y", false, SENSITIVE), Decision::Excluded);
    assert_eq!(decide(&lists, "foo", true, SENSITIVE), Decision::None);
    assert!(!wildmatch(b"a**/b", b"a/x/b", MatchFlags::pathname(false)));
}
