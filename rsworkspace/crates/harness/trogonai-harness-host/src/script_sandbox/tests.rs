use super::*;

#[test]
fn console_text_within_the_bound_is_kept_as_written() {
    let console = ScriptConsole::new("one\ntwo\n");
    assert_eq!(console.as_str(), "one\ntwo\n");
}

#[test]
fn console_text_past_the_bound_keeps_whole_lines_and_says_so() {
    let lines: String = (0..1000).map(|i| format!("line {i}\n")).collect();
    let console = ScriptConsole::new(lines);
    let text = console.as_str();
    assert!(text.len() <= ScriptConsole::MAX_BYTES, "{} bytes", text.len());
    let (kept, notice) = text
        .strip_suffix('\n')
        .and_then(|text| text.rsplit_once('\n'))
        .expect("a notice line after the kept lines");
    assert_eq!(notice, ScriptConsole::TRUNCATED);
    let last = kept.lines().last().expect("some lines are kept");
    assert!(last.starts_with("line ") && last[5..].parse::<u32>().is_ok(), "{last}");
}

#[test]
fn a_first_line_longer_than_the_bound_is_cut_inside_itself() {
    let console = ScriptConsole::new("\u{e9}".repeat(ScriptConsole::MAX_BYTES));
    let text = console.as_str();
    assert!(text.len() <= ScriptConsole::MAX_BYTES);
    assert!(text.starts_with('\u{e9}'));
    assert!(text.ends_with(&format!("\n{}\n", ScriptConsole::TRUNCATED)));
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
