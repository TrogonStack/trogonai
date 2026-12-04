use super::*;

fn expect_cases(cases: &[(&str, &str, bool)], flags: MatchFlags) {
    for &(pattern, text, expected) in cases {
        assert_eq!(
            wildmatch(pattern.as_bytes(), text.as_bytes(), flags),
            expected,
            "pattern={pattern:?} text={text:?}"
        );
    }
}

#[test]
fn literal_single_character_and_bracket_rules_match_like_git() {
    expect_cases(
        &[
            ("foo", "foo", true),
            ("foo", "bar", false),
            ("", "", true),
            ("???", "foo", true),
            ("??", "foo", false),
            ("*", "foo", true),
            ("f*", "foo", true),
            ("*f", "foo", false),
            ("*foo*", "foo", true),
            ("*ob*a*r*", "foobar", true),
            ("*ab", "aaaaaaabababab", true),
            ("foo\\*", "foo*", true),
            ("foo\\*bar", "foobar", false),
            ("f\\\\oo", "f\\oo", true),
            ("*[al]?", "ball", true),
            ("[ten]", "ten", false),
            ("t[a-g]n", "ten", true),
            ("t[!a-g]n", "ten", false),
            ("t[!a-g]n", "ton", true),
            ("t[^a-g]n", "ton", true),
            ("a[]]b", "a]b", true),
            ("a[]-]b", "a-b", true),
            ("a[]-]b", "aab", false),
            ("a[]a-]b", "aab", true),
            ("]", "]", true),
            ("[[:digit:]]x", "7x", true),
            ("[[:digit:]]x", "ax", false),
            ("[[:bogus:]]", "a", false),
            ("[abc", "a", false),
        ],
        MatchFlags::pathname(false),
    );
}

#[test]
fn pathname_rules_keep_slashes_and_double_asterisks_apart() {
    expect_cases(
        &[
            ("foo*bar", "foo/baz/bar", false),
            ("foo**bar", "foo/baz/bar", false),
            ("foo**bar", "foobazbar", true),
            ("foo/**/bar", "foo/baz/bar", true),
            ("foo/**/bar", "foo/b/a/z/bar", true),
            ("foo/**/bar", "foo/bar", true),
            ("foo/**/**/bar", "foo/bar", true),
            ("foo?bar", "foo/bar", false),
            ("foo[/]bar", "foo/bar", false),
            ("foo[^a-z]bar", "foo/bar", false),
            ("**/foo", "foo", true),
            ("**/foo", "bar/baz/foo", true),
            ("*/foo", "bar/baz/foo", false),
            ("**/bar*", "foo/bar/baz", false),
            ("**/bar/*", "deep/foo/bar/baz", true),
            ("**/bar/*", "deep/foo/bar/baz/", false),
            ("**/bar/**", "deep/foo/bar/baz/", true),
            ("**/bar/*", "deep/foo/bar", false),
            ("**/bar**", "foo/bar/baz", false),
            ("*/bar/**", "foo/bar/baz/x", true),
            ("*/bar/**", "deep/foo/bar/baz/x", false),
            ("**", "a/b/c", true),
            ("a/*", "a/b/c", false),
        ],
        MatchFlags::pathname(false),
    );
}

#[test]
fn case_folding_is_ascii_only_and_keeps_the_escape_quirk() {
    expect_cases(
        &[
            ("FOO", "foo", true),
            ("f*O", "Foo", true),
            ("[a-c]x", "Bx", true),
            ("[[:upper:]]x", "bx", true),
            ("\\Ax", "ax", false),
            ("\u{c9}", "\u{e9}", false),
        ],
        MatchFlags::pathname(true),
    );
}

#[test]
fn a_nul_byte_ends_the_pattern_like_a_c_string() {
    assert!(wildmatch(b"ab\0zz", b"ab", MatchFlags::pathname(false)));
}

#[test]
fn hostile_patterns_stop_at_the_step_budget_instead_of_backtracking_forever() {
    let long_text = format!("{}b", "a/".repeat(200));
    let hostile = [
        format!("{}c", "*/".repeat(40)),
        format!("{}c", "**/".repeat(30)),
        "*a*a*a*a*a*a*a*a*a*a*a*a*c".to_owned(),
        "a/**/a/**/a/**/a/**/a/**/a/**/c".to_owned(),
    ];
    for pattern in &hostile {
        assert!(!wildmatch(
            pattern.as_bytes(),
            long_text.as_bytes(),
            MatchFlags::pathname(false)
        ));
        assert!(!wildmatch(
            pattern.as_bytes(),
            long_text.as_bytes(),
            MatchFlags::default()
        ));
    }
    assert!(wildmatch(b"**/b", long_text.as_bytes(), MatchFlags::pathname(false)));
    assert!(wildmatch(
        b"a/**/a/b",
        long_text.as_bytes(),
        MatchFlags::pathname(false)
    ));
}
