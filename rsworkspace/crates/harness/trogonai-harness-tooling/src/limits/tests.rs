use super::*;

#[test]
fn short_output_passes_through_unchanged() {
    let result = OutputLimit { max_bytes: 100 }.apply("hello".into());
    assert_eq!(result.text, "hello");
    assert!(!result.was_truncated());
}

#[test]
fn long_output_is_clamped_and_annotated() {
    let limit = OutputLimit { max_bytes: 1024 };
    let result = limit.apply("a".repeat(4000));
    assert!(result.was_truncated());
    assert!(result.text.contains("original 4000 bytes"));
    assert_eq!(result.dropped_bytes, 4000 - (result.text.len() - notice_len(&result)));
}

#[test]
fn the_notice_is_charged_against_the_cap_rather_than_added_to_it() {
    let limit = OutputLimit { max_bytes: 1024 };
    let result = limit.apply("a".repeat(4000));
    assert!(
        result.text.len() <= 1024,
        "a cap that the notice pushes past is not a cap: {} bytes",
        result.text.len()
    );
}

#[test]
fn truncation_never_splits_a_character() {
    let limit = OutputLimit { max_bytes: 1024 };
    let result = limit.apply("🙂".repeat(1000));
    let body = result.text.split("\n... [tool result truncated").next().expect("body");
    assert!(body.chars().all(|character| character == '🙂'));
    assert_eq!(body.len() % 4, 0, "cut back to a character boundary");
    assert!(result.text.len() <= 1024);
}

#[test]
fn a_cap_with_no_room_for_an_excerpt_yields_the_notice_alone() {
    let result = OutputLimit { max_bytes: 8 }.apply("a".repeat(100));
    assert!(result.text.starts_with("\n... [tool result truncated"));
    assert_eq!(result.dropped_bytes, 100);
}

#[test]
fn a_setting_that_asks_for_nothing_gets_the_default() {
    assert_eq!(OutputLimit::resolved(None), OutputLimit::DEFAULT);
    assert_eq!(OutputLimit::resolved(Some(2048)).max_bytes, 2048);
}

#[test]
fn a_caller_written_notice_replaces_the_default_one_without_escaping_the_cap() {
    let limit = OutputLimit { max_bytes: 64 };
    let clamped = limit.apply_with_notice(&"a".repeat(500), "\n[cut]\n");
    assert!(clamped.len() <= 64);
    assert!(clamped.ends_with("\n[cut]\n"));
    assert!(!clamped.contains("tool result truncated"));
}

#[test]
fn text_that_fits_keeps_its_caller_written_notice_off() {
    let clamped = OutputLimit { max_bytes: 64 }.apply_with_notice("short", "\n[cut]\n");
    assert_eq!(clamped, "short");
}

#[test]
fn a_notice_with_no_room_left_for_an_excerpt_stands_alone() {
    let clamped = OutputLimit { max_bytes: 4 }.apply_with_notice("aaaaaaaa", "\n[cut]\n");
    assert_eq!(clamped, "\n[cut]\n");
}

fn notice_len(result: &TruncatedOutput) -> usize {
    result.text.len()
        - result
            .text
            .split("\n... [tool result truncated")
            .next()
            .expect("body")
            .len()
}
