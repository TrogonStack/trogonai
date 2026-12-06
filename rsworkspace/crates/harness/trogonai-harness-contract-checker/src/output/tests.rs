use super::*;

#[test]
fn repeated_lines_collapse_into_a_count() {
    let mut output = CheckOutput::default();
    output.push(b"start\nwarn\nwarn\nwarn\nend\n");
    assert_eq!(
        output.finish(),
        "start\nwarn\n[previous line repeated 2 more times]\nend"
    );
}

#[test]
fn too_many_lines_keep_both_ends_and_count_the_middle() {
    let mut output = CheckOutput::default();
    for index in 0..100 {
        output.push(format!("line {index}\n").as_bytes());
    }
    let report = output.finish();
    let lines: Vec<&str> = report.lines().collect();
    assert_eq!(lines.len(), KEPT_LINES + 1);
    assert_eq!(lines[0], "line 0");
    assert_eq!(lines[KEPT_HEAD_LINES - 1], format!("line {}", KEPT_HEAD_LINES - 1));
    assert_eq!(lines[KEPT_HEAD_LINES], "[... 40 lines omitted ...]");
    assert_eq!(
        lines[KEPT_HEAD_LINES + 1],
        format!("line {}", 100 - (KEPT_LINES - KEPT_HEAD_LINES))
    );
    assert_eq!(lines[KEPT_LINES], "line 99");
}

#[test]
fn the_first_error_and_the_final_verdict_both_survive_long_output() {
    let mut output = CheckOutput::default();
    output.push(b"error[E0308]: mismatched types in src/lib.rs:3\n");
    for _ in 0..(2 * KEPT_BYTES / 16) {
        output.push(b"compiling crate\n");
        output.push(b"running a test\n");
    }
    output.push(b"test result: FAILED. 0 passed; 1 failed\n");
    let report = output.finish();
    assert!(
        report.starts_with("error[E0308]: mismatched types in src/lib.rs:3\n"),
        "{report}"
    );
    assert!(report.ends_with("test result: FAILED. 0 passed; 1 failed"), "{report}");
    assert!(report.contains(" bytes omitted ...]"), "{report}");
    assert!(report.lines().count() <= KEPT_LINES + 1);
}

#[test]
fn a_character_cut_by_the_byte_window_is_dropped_whole() {
    let mut output = CheckOutput::default();
    output.push("\u{e9}".repeat(KEPT_BYTES).as_bytes());
    output.push(b"\nthe reason");
    let report = output.finish();
    assert!(
        !report.contains('\u{fffd}'),
        "a replacement character means a split one"
    );
    assert!(report.ends_with("the reason"));
}
