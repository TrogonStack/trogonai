use super::*;

#[test]
fn console_text_within_the_bound_is_kept_as_written() {
    let console = ScriptConsole::new("one\ntwo\n");
    assert_eq!(console.as_str(), "one\ntwo\n");
}

#[test]
fn console_text_past_the_bound_keeps_whole_lines_from_both_ends_and_says_so() {
    let lines: String = (0..1000).map(|i| format!("line {i}\n")).collect();
    let console = ScriptConsole::new(lines.clone());
    let text = console.as_str();
    assert!(text.len() <= ScriptConsole::MAX_BYTES, "{} bytes", text.len());
    let marker = text
        .lines()
        .find(|line| line.starts_with("[... "))
        .expect("a line saying output was omitted");
    let (head, tail) = text.split_once(marker).expect("the marker between the ends");
    let omitted: usize = marker[5..].split(' ').next().expect("count").parse().expect("a count");
    assert_eq!(head.len() + omitted + tail.len() - 1, lines.len());
    for line in head.lines().chain(tail[1..].lines()) {
        assert!(line.starts_with("line ") && line[5..].parse::<u32>().is_ok(), "{line}");
    }
    assert!(head.starts_with("line 0\n"));
}

#[test]
fn the_last_line_a_program_printed_survives_the_bound() {
    let mut buffer = ScriptConsoleBuffer::default();
    for index in 0..10_000 {
        buffer.print(&format!("progress {index}"));
    }
    buffer.print("result: 42 rows loaded");
    let console = buffer.console();
    assert!(console.as_str().len() <= ScriptConsole::MAX_BYTES);
    assert!(console.as_str().starts_with("progress 0\n"));
    assert!(
        console.as_str().ends_with("result: 42 rows loaded\n"),
        "the last line printed was dropped"
    );
}

#[test]
fn a_first_line_longer_than_the_bound_is_cut_inside_itself() {
    let console = ScriptConsole::new("\u{e9}".repeat(ScriptConsole::MAX_BYTES));
    let text = console.as_str();
    assert!(text.len() <= ScriptConsole::MAX_BYTES);
    assert!(text.starts_with('\u{e9}'));
    assert!(text.ends_with('\u{e9}'));
    assert!(text.contains("\n[... "), "{text}");
}

#[test]
fn a_derived_seed_is_the_same_for_the_same_identity_and_differs_otherwise() {
    let at = SystemTime::UNIX_EPOCH;
    assert_eq!(
        ScriptInputs::derived(at, "q-call").seed(),
        ScriptInputs::derived(at, "q-call").seed()
    );
    assert_ne!(
        ScriptInputs::derived(at, "q-call").seed(),
        ScriptInputs::derived(at, "z-call").seed()
    );
}
