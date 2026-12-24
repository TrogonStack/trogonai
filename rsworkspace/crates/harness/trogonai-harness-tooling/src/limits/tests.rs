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
    assert!(
        result
            .text
            .contains(&format!("{} of 4000 bytes omitted", result.dropped_bytes))
    );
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
    let (head, rest) = result.text.split_once("\n... [tool result truncated").expect("notice");
    let tail = rest.split_once("]\n").expect("notice end").1;
    for body in [head, tail] {
        assert!(body.chars().all(|character| character == '🙂'));
        assert_eq!(body.len() % 4, 0, "cut on a character boundary");
    }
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
    assert!(clamped.contains("\n[cut]\n"));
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

#[test]
fn the_end_of_long_output_survives_the_cap() {
    let output = format!(
        "running 400 tests\n{}test result: FAILED. 399 passed; 1 failed\n",
        "test ok\n".repeat(20_000)
    );
    let result = OutputLimit::DEFAULT.apply(output);
    assert!(result.text.len() <= OutputLimit::DEFAULT.max_bytes);
    assert!(result.text.starts_with("running 400 tests\n"));
    assert!(
        result.text.ends_with("test result: FAILED. 399 passed; 1 failed\n"),
        "the verdict at the end was dropped"
    );
}

#[test]
fn the_end_of_long_text_survives_a_caller_written_notice() {
    let text = format!("{}error: the last line\n", "a".repeat(500));
    let clamped = OutputLimit { max_bytes: 64 }.apply_with_notice(&text, "\n[cut]\n");
    assert!(clamped.ends_with("error: the last line\n"), "{clamped}");
}

fn notice_len(result: &TruncatedOutput) -> usize {
    let start = result.text.find("\n... [tool result truncated").expect("notice");
    let end = result.text[start..].find("]\n").expect("notice end") + start + 2;
    end - start
}
