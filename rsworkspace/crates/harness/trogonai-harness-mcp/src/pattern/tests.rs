use super::{Limits, PatternError, matches, validate};

const fn limits() -> Limits {
    Limits {
        max_depth: 32,
        max_states: 4096,
        max_repeat: 1024,
        max_steps: 1_000_000,
    }
}

fn is_match(pattern: &str, text: &str) -> bool {
    let mut steps = 0;
    matches(pattern, text, &limits(), &mut steps).expect("the pattern is accepted")
}

#[test]
fn the_json_schema_interoperability_subset_behaves() {
    assert!(is_match("^[a-z]+$", "abc"));
    assert!(!is_match("^[a-z]+$", "abC"));
    assert!(is_match("^\\d{3}-\\d{4}$", "555-1234"));
    assert!(!is_match("^\\d{3}-\\d{4}$", "555-123"));
    assert!(is_match("^(foo|bar)$", "bar"));
    assert!(!is_match("^(foo|bar)$", "baz"));
    assert!(is_match("a.c", "abc"));
    assert!(!is_match("^a.c$", "a\nc"));
    assert!(is_match("^\\w+@\\w+\\.[a-z]{2,}$", "someone@example.com"));
    assert!(is_match("^x?y*z+$", "yzz"));
    assert!(is_match("^$", ""));
    assert!(!is_match("^$", "a"));
    assert!(is_match("^\\p{Letter}+$", "\u{3c0}\u{754c}"));
    assert!(!is_match("^\\p{L}+$", "\u{3c0}1"));
    assert!(is_match("^\\u{1F600}$", "\u{1F600}"));
}

#[test]
fn a_pattern_is_a_search_and_not_an_anchor() {
    assert!(is_match("b", "abc"));
    assert!(is_match("[0-9]", "no digits here except 7"));
    assert!(!is_match("^b", "abc"));
    assert!(is_match("c$", "abc"));
    assert!(!is_match("b$", "abc"));
}

#[test]
fn ecmascript_whitespace_has_exactly_the_boundaries_the_spec_names() {
    for codepoint in [
        0x09_u32, 0x0A, 0x0B, 0x0C, 0x0D, 0x20, 0xA0, 0x1680, 0x2000, 0x200A, 0x2028, 0x2029, 0x202F, 0x205F, 0x3000,
        0xFEFF,
    ] {
        let character = char::from_u32(codepoint).expect("the codepoint is a character");
        assert!(
            is_match("^\\s$", &character.to_string()),
            "{codepoint:#x} is whitespace"
        );
    }
    for codepoint in [0x08_u32, 0x1F, 0x21, 0x9F, 0x1FFF, 0x200B, 0x2027, 0x3001, 0xFEFE] {
        let character = char::from_u32(codepoint).expect("the codepoint is a character");
        assert!(
            is_match("^\\S$", &character.to_string()),
            "{codepoint:#x} is not whitespace"
        );
    }
}

#[test]
fn the_space_escapes_agree_standalone_and_inside_a_class() {
    assert!(is_match("^\\s+$", " \t\n"));
    assert!(!is_match("^\\s+$", " a "));
    assert!(is_match("^\\S+$", "abc"));
    assert!(!is_match("^\\S+$", "ab c"));
    assert!(is_match("^[\\s]+$", " \t"));
    assert!(is_match("^[\\S]+$", "abc"));
    assert!(is_match("^[\\s\\S]+$", "a b"));
    assert!(is_match("^[^\\s]+$", "abc"));
    assert!(!is_match("^[^\\s]+$", "a b"));
}

#[test]
fn a_class_reads_its_dashes_and_its_escapes() {
    assert!(is_match("^[\\s-]+$", " -"));
    assert!(is_match("^[a-]+$", "a-"));
    assert!(is_match("^[]]$", "]"));
    assert!(is_match("^[\\0]$", "\0"));
    assert!(is_match("^[\\x41-\\x43]+$", "ABC"));
    assert!(!is_match("^[\\x41-\\x43]+$", "D"));
    assert_eq!(validate("[\\s-a]", &limits()), Err(PatternError::Invalid));
    assert_eq!(validate("[z-a]", &limits()), Err(PatternError::Invalid));
    assert_eq!(validate("[a", &limits()), Err(PatternError::Invalid));
}

#[test]
fn unsupported_constructs_are_refused_rather_than_approximated() {
    for pattern in [
        "(?:a)",
        "(?=a)",
        "(?<name>a)",
        "(a)\\1",
        "\\b",
        "\\B",
        "\\cA",
        "\\k<a>",
        "*a",
        "+a",
        "?a",
        "a{2,1}",
        "a**",
        "^*",
        "$?",
        "(a",
        "a)",
        "\\",
        "\\q",
        "\\u{110000}",
        "\\p{Nd}",
    ] {
        assert_eq!(
            validate(pattern, &limits()),
            Err(PatternError::Invalid),
            "{pattern} is refused"
        );
    }
}

#[test]
fn a_lazy_quantifier_parses_and_changes_nothing() {
    assert!(is_match("^a+?$", "aaa"));
    assert!(is_match("^a*?b$", "aab"));
    assert!(is_match("^a{1,3}?$", "aa"));
    assert_eq!(validate("a+??", &limits()), Err(PatternError::Invalid));
}

#[test]
fn the_limits_stop_a_pattern_that_would_cost_too_much() {
    let shallow = Limits {
        max_depth: 4,
        ..limits()
    };
    assert!(validate("((((a))))", &shallow).is_ok());
    assert_eq!(validate("(((((a)))))", &shallow), Err(PatternError::LimitExceeded));

    let short_repeat = Limits {
        max_repeat: 8,
        ..limits()
    };
    assert!(validate("a{8}", &short_repeat).is_ok());
    assert_eq!(validate("a{9}", &short_repeat), Err(PatternError::LimitExceeded));

    let few_states = Limits {
        max_states: 4,
        ..limits()
    };
    assert_eq!(validate("abcdefgh", &few_states), Err(PatternError::LimitExceeded));

    let mut steps = 0;
    let short_walk = Limits {
        max_steps: 64,
        ..limits()
    };
    assert_eq!(
        matches("(a|aa)*b", "aaaaaaaaaaaaaaaa", &short_walk, &mut steps),
        Err(PatternError::LimitExceeded)
    );
}

#[test]
fn the_step_budget_carries_across_calls() {
    let mut steps = 0;
    assert!(matches("^a$", "a", &limits(), &mut steps).is_ok());
    let after_first = steps;
    assert!(after_first > 0);
    assert!(matches("^a$", "a", &limits(), &mut steps).is_ok());
    assert!(steps > after_first);
}

#[test]
fn a_pathological_alternation_still_answers_in_bounded_work() {
    let mut steps = 0;
    let text = "a".repeat(64);
    assert_eq!(matches("^(a|aa)*$", &text, &limits(), &mut steps), Ok(true));
    assert!(steps < limits().max_steps);
}
