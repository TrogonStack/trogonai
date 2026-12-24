//! Proves Ctrl+O opens the full transcript on its own screen in the real
//! binary, and that closing it gives the inline view back.
//!
//! Uses the re-exec/shepherd dance in `support/pty_harness.rs`; see that
//! module for why each test is gated the way it is.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests as terminal_acceptance;

use std::time::Duration;

use trogonai_harness_terminal::engine::Grid;

const ALTERNATE_SCREEN_ENTER: &[u8] = b"\x1b[?1049h";
const ALTERNATE_SCREEN_LEAVE: &[u8] = b"\x1b[?1049l";
const REPLIES: [&str; 3] = ["FIRST_REPLY_DONE", "SECOND_REPLY_DONE", "THIRD_REPLY_DONE"];

/// Three turns plus two open-and-close cycles outlast the default watchdog.
const WATCHDOG: Duration = Duration::from_secs(60);
const SCREEN_WAIT: Duration = Duration::from_secs(5);

/// What a terminal shows after everything the binary wrote so far.
struct Screen {
    grid: Grid,
    rows: u16,
}

impl Screen {
    fn new(startup: &[u8]) -> Self {
        // The harness leaves the PTY at the size the binary falls back to.
        let mut screen = Self::sized(80, 24);
        screen.feed(startup);
        screen
    }

    fn sized(cols: u16, rows: u16) -> Self {
        let mut grid = Grid::new(cols, rows).expect("the test size is valid");
        grid.set_defer_sync_updates(false);
        Self { grid, rows }
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.grid.feed(bytes).expect("native output is valid VT input");
    }

    fn text(&self) -> String {
        let mut text = String::new();
        for row in 1..=self.rows {
            self.grid.row_text_trimmed(row, &mut text);
            text.push('\n');
        }
        text
    }

    /// Resizes the way a terminal that does not reflow its normal buffer
    /// would, so leftovers from the old geometry stay visible to assertions.
    fn resize(&mut self, cols: u16, rows: u16) {
        self.grid.resize(cols, rows).expect("the test size is valid");
        self.rows = rows;
    }

    fn last_row(&self) -> String {
        let mut text = String::new();
        self.grid.row_text_trimmed(self.rows, &mut text);
        text
    }

    fn alternate(&self) -> bool {
        self.grid
            .render_snapshot()
            .expect("the grid renders")
            .modes()
            .alternate_screen
    }
}

fn completed_turns(pty: &pty_harness::AcceptancePty, screen: &mut Screen) {
    for (prompt, reply) in ["one", "two", "three"].into_iter().zip(REPLIES) {
        pty.submit(prompt);
        screen.feed(&pty.until(reply));
    }
    // Let the last reply's settled footer commit before the shortcut arrives.
    screen.feed(&pty_harness::read_master_for(&pty.master, Duration::from_millis(500)));
}

fn send_and_read_until(pty: &pty_harness::AcceptancePty, screen: &mut Screen, bytes: &[u8], marker: &[u8]) -> Vec<u8> {
    pty_harness::write_master(&pty.master, bytes);
    let output =
        pty_harness::read_master_until(&pty.master, SCREEN_WAIT, |output| pty_harness::contains(output, marker));
    screen.feed(&output);
    // A frame can follow the screen switch in a later write.
    let rest = pty_harness::read_master_for(&pty.master, Duration::from_millis(500));
    screen.feed(&rest);
    [output, rest].concat()
}

fn assert_full_transcript_open(output: &[u8], screen: &Screen, how: &str) {
    assert!(
        pty_harness::contains(output, ALTERNATE_SCREEN_ENTER),
        "{how} did not enter the alternate screen: {}",
        String::from_utf8_lossy(output)
    );
    assert!(screen.alternate(), "{how} left the terminal on the normal screen");
    let text = screen.text();
    for reply in REPLIES {
        assert!(text.contains(reply), "{how} did not show {reply}:\n{text}");
    }
    assert!(
        text.contains("ctrl+o close"),
        "{how} did not show how to leave:\n{text}"
    );
}

fn assert_inline_view_restored(output: &[u8], screen: &Screen, how: &str) {
    assert!(
        pty_harness::contains(output, ALTERNATE_SCREEN_LEAVE),
        "{how} did not leave the alternate screen: {}",
        String::from_utf8_lossy(output)
    );
    assert!(!screen.alternate(), "{how} left the alternate screen up");
    let text = screen.text();
    assert!(
        !text.contains("ctrl+o close"),
        "{how} left the full-transcript hint on the inline view:\n{text}"
    );
    assert!(
        text.contains(REPLIES[2]),
        "{how} did not bring the inline transcript back:\n{text}"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn ctrl_o_opens_the_full_transcript_and_escape_or_ctrl_o_closes_it() {
    const TEST: &str = "ctrl_o_opens_the_full_transcript_and_escape_or_ctrl_o_closes_it";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider =
        terminal_acceptance::Provider::new(REPLIES.into_iter().map(terminal_acceptance::Reply::Text).collect());
    let profile = terminal_acceptance::Profile::new("full-transcript", Some(provider.url()), false);
    let pty = pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], WATCHDOG);
    let mut screen = Screen::new(&pty.startup);
    completed_turns(&pty, &mut screen);

    let opened = send_and_read_until(&pty, &mut screen, b"\x0f", ALTERNATE_SCREEN_ENTER);
    assert_full_transcript_open(&opened, &screen, "raw Ctrl+O");
    // Escape on its own is only an Escape once the decoder stops waiting for
    // the rest of a sequence, which the read above already allowed for.
    let closed = send_and_read_until(&pty, &mut screen, b"\x1b", ALTERNATE_SCREEN_LEAVE);
    assert_inline_view_restored(&closed, &screen, "Escape");

    // The kitty keyboard protocol the binary asks for reports Ctrl+O this way.
    let opened = send_and_read_until(&pty, &mut screen, b"\x1b[111;5u", ALTERNATE_SCREEN_ENTER);
    assert_full_transcript_open(&opened, &screen, "CSI-u Ctrl+O");
    let closed = send_and_read_until(&pty, &mut screen, b"\x0f", ALTERNATE_SCREEN_LEAVE);
    assert_inline_view_restored(&closed, &screen, "a second Ctrl+O");

    pty.finish();
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn resizing_the_open_full_transcript_repaints_it_at_the_new_size() {
    const TEST: &str = "resizing_the_open_full_transcript_repaints_it_at_the_new_size";
    const COLS: u16 = 50;
    const ROWS: u16 = 16;
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider =
        terminal_acceptance::Provider::new(REPLIES.into_iter().map(terminal_acceptance::Reply::Text).collect());
    let profile = terminal_acceptance::Profile::new("full-transcript-resize", Some(provider.url()), false);
    let pty = pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], WATCHDOG);
    let mut screen = Screen::new(&pty.startup);
    completed_turns(&pty, &mut screen);
    let opened = send_and_read_until(&pty, &mut screen, b"\x0f", ALTERNATE_SCREEN_ENTER);
    assert_full_transcript_open(&opened, &screen, "Ctrl+O before the resize");

    // Changing the master's window size signals the foreground process, as a
    // terminal emulator does when its window is dragged smaller.
    rustix::termios::tcsetwinsize(
        &pty.master,
        rustix::termios::Winsize {
            ws_row: ROWS,
            ws_col: COLS,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .expect("the PTY accepts a new size");
    // The repaint clears and homes the screen, so a fresh grid at the new size
    // reads it exactly as the resized terminal would, once it is told the
    // alternate screen is already up.
    let mut resized = Screen::sized(COLS, ROWS);
    resized.feed(ALTERNATE_SCREEN_ENTER);
    let hint_row = format!("\x1b[{ROWS};1H");
    let repaint = pty_harness::read_master_until(&pty.master, SCREEN_WAIT, |output| {
        pty_harness::contains(output, hint_row.as_bytes())
    });
    let repaint = [
        repaint,
        pty_harness::read_master_for(&pty.master, Duration::from_millis(500)),
    ]
    .concat();
    resized.feed(&repaint);

    assert!(
        !pty_harness::contains(&repaint, ALTERNATE_SCREEN_LEAVE) && resized.alternate(),
        "the resize closed the full transcript: {}",
        String::from_utf8_lossy(&repaint)
    );
    let text = resized.text();
    assert!(
        resized.last_row().starts_with("full detail"),
        "the navigation hint is not on the new last row:\n{text}"
    );
    assert!(text.contains(REPLIES[2]), "the repaint lost the latest reply:\n{text}");

    let closed = send_and_read_until(&pty, &mut resized, b"\x1b", ALTERNATE_SCREEN_LEAVE);
    assert!(
        pty_harness::contains(&closed, ALTERNATE_SCREEN_LEAVE),
        "Escape after the resize did not leave the alternate screen"
    );
    assert!(
        !resized.alternate(),
        "Escape after the resize left the alternate screen up"
    );
    pty.finish();
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn an_approval_arriving_while_the_full_transcript_is_open_takes_the_terminal() {
    const TEST: &str = "an_approval_arriving_while_the_full_transcript_is_open_takes_the_terminal";
    const QUESTION: &str = "Would you like to run the following command?";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        terminal_acceptance::Reply::Text(REPLIES[0]),
        // Held long enough that Ctrl+O is certainly open when it lands.
        terminal_acceptance::Reply::DelayedShell {
            id: "approval-handoff",
            command: "printf 'HANDOFF_%s\\n' 'COMMAND_RAN'",
            delay: Duration::from_secs(2),
        },
        terminal_acceptance::Reply::Text("AFTER_APPROVAL_DONE"),
    ]);
    let profile = terminal_acceptance::Profile::new("full-transcript-approval", Some(provider.url()), false);
    let pty = pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], WATCHDOG);
    let mut screen = Screen::new(&pty.startup);
    pty.submit("one");
    screen.feed(&pty.until(REPLIES[0]));
    screen.feed(&pty_harness::read_master_for(&pty.master, Duration::from_millis(500)));

    pty.submit("run the fixture command");
    let opened = send_and_read_until(&pty, &mut screen, b"\x0f", ALTERNATE_SCREEN_ENTER);
    assert!(
        screen.alternate() && screen.text().contains("ctrl+o close"),
        "Ctrl+O did not open the full transcript before the approval: {}",
        String::from_utf8_lossy(&opened)
    );

    let handed_off = pty_harness::read_master_until(&pty.master, SCREEN_WAIT, |output| {
        pty_harness::contains(output, ALTERNATE_SCREEN_LEAVE) && pty_harness::contains(output, QUESTION.as_bytes())
    });
    screen.feed(&handed_off);
    screen.feed(&pty_harness::read_master_for(&pty.master, Duration::from_millis(500)));
    assert!(
        !screen.alternate(),
        "the approval stayed hidden behind the full transcript: {}",
        String::from_utf8_lossy(&handed_off)
    );
    let text = screen.text();
    assert!(
        text.contains(QUESTION) && !text.contains("ctrl+o close"),
        "the inline view does not show the approval:\n{text}"
    );

    // The answer reaches the approval, not the closed transcript screen.
    pty_harness::write_master(&pty.master, b"1");
    pty.until("AFTER_APPROVAL_DONE");
    assert!(
        pty_harness::tool_result(&provider.request(2), "approval-handoff").contains("HANDOFF_COMMAND_RAN"),
        "the approved command did not run"
    );
    pty.finish();
}

/// Long enough to wrap at [`NARROW_COLS`], so a repaint at the old width
/// leaves visible fragments behind.
const WRAPPING_REPLIES: [&str; 3] = [
    "FIRST_REPLY_DONE with enough words that it has to wrap once narrowed",
    "SECOND_REPLY_DONE likewise long enough to wrap when the window shrinks",
    "THIRD_REPLY_DONE",
];
const NARROW_COLS: u16 = 50;
const NARROW_ROWS: u16 = 16;

fn shrink(pty: &pty_harness::AcceptancePty, screen: &mut Screen) {
    resize_to(pty, screen, NARROW_COLS, NARROW_ROWS);
}

fn resize_to(pty: &pty_harness::AcceptancePty, screen: &mut Screen, cols: u16, rows: u16) {
    screen.resize(cols, rows);
    rustix::termios::tcsetwinsize(
        &pty.master,
        rustix::termios::Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .expect("the PTY accepts a new size");
    screen.feed(&pty_harness::read_master_for(&pty.master, Duration::from_secs(1)));
}

/// Fails when a row holds a piece of a wrapping reply without being one of
/// that reply's rows as wrapped at `cols`: the mark of a frame painted for
/// another geometry and never erased.
fn assert_no_leftovers(text: &str, cols: u16, how: &str) {
    let width = usize::from(cols);
    for reply in &WRAPPING_REPLIES[..2] {
        let rows: Vec<&str> = (0..reply.len())
            .step_by(width)
            .map(|start| reply[start..reply.len().min(start + width)].trim_end())
            .collect();
        for (number, row) in text.lines().enumerate() {
            // Pieces come from after the marker word, which every reply shares a
            // stem of, so a marker row of another reply is not a leftover.
            let words = reply.find(' ').expect("a wrapping reply has words");
            let holds_piece = (words..=reply.len() - 8).any(|start| row.contains(&reply[start..start + 8]));
            assert!(
                !holds_piece || rows.contains(&row),
                "{how}: row {} holds a leftover of a reply:\n{text}",
                number + 1
            );
        }
    }
}

fn start_wrapping(
    test: &str,
    label: &str,
    extra: Vec<terminal_acceptance::Reply>,
) -> (terminal_acceptance::Provider, pty_harness::AcceptancePty, Screen) {
    let mut replies: Vec<_> = WRAPPING_REPLIES
        .into_iter()
        .map(terminal_acceptance::Reply::Text)
        .collect();
    replies.extend(extra);
    let provider = terminal_acceptance::Provider::new(replies);
    let profile = terminal_acceptance::Profile::new(label, Some(provider.url()), false);
    let pty = pty_harness::AcceptancePty::start_with_watchdog(test, &profile, &["tui"], &[], WATCHDOG);
    let mut screen = Screen::new(&pty.startup);
    for (prompt, reply) in ["one", "two", "three"].into_iter().zip(REPLIES) {
        pty.submit(prompt);
        screen.feed(&pty.until(reply));
    }
    wait_for_settled_footer(&pty, &mut screen, REPLIES[2]);
    screen.feed(&pty_harness::read_master_for(&pty.master, Duration::from_millis(500)));
    (provider, pty, screen)
}

/// Reads until the turn that ended with `reply` shows its settled footer,
/// so a view is never captured while that turn still reads `Thinking`.
fn wait_for_settled_footer(pty: &pty_harness::AcceptancePty, screen: &mut Screen, reply: &str) {
    let deadline = std::time::Instant::now() + SCREEN_WAIT;
    while !turn_settled(&screen.text(), reply) {
        assert!(
            std::time::Instant::now() < deadline,
            "the turn ending in {reply} never settled:\n{}",
            screen.text()
        );
        screen.feed(&pty_harness::read_master_for(&pty.master, Duration::from_millis(100)));
    }
}

/// True once the first non-empty row after the last row holding `reply` is a
/// settled turn footer such as `0s (↑2 ↓4)`.
fn turn_settled(text: &str, reply: &str) -> bool {
    let rows: Vec<&str> = text.lines().collect();
    let Some(at) = rows.iter().rposition(|row| row.contains(reply)) else {
        return false;
    };
    rows[at + 1..]
        .iter()
        .map(|row| row.trim())
        .find(|row| !row.is_empty())
        .and_then(|row| row.split_whitespace().next())
        .is_some_and(is_elapsed)
}

/// Whether `word` is an elapsed time as the TUI prints it: `5s`, `18m0s`,
/// `1h1m3s`.
fn is_elapsed(word: &str) -> bool {
    let mut digits = false;
    let mut last_unit = None;
    for c in word.chars() {
        match c {
            '0'..='9' => digits = true,
            'h' | 'm' | 's' if digits => {
                digits = false;
                last_unit = Some(c);
            }
            _ => return false,
        }
    }
    !digits && last_unit == Some('s')
}

/// Replaces every elapsed time in `text`, so views captured a second apart
/// compare equal: `0s (↑2 ↓4)` and `Thinking (1s)` both lose their clock.
fn without_elapsed_time(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, normalized: &mut String| {
        normalized.push_str(if is_elapsed(word) { "<elapsed>" } else { word });
        word.clear();
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            word.push(c);
        } else {
            flush(&mut word, &mut normalized);
            normalized.push(c);
        }
    }
    flush(&mut word, &mut normalized);
    normalized
}

fn inline_view_after_resizing(test: &str, open_while_resizing: bool) -> String {
    let label = if open_while_resizing {
        "full-transcript-resize-close"
    } else {
        "full-transcript-resize-inline"
    };
    let (_provider, pty, mut screen) = start_wrapping(test, label, Vec::new());
    if open_while_resizing {
        send_and_read_until(&pty, &mut screen, b"\x0f", ALTERNATE_SCREEN_ENTER);
    }
    shrink(&pty, &mut screen);
    if open_while_resizing {
        send_and_read_until(&pty, &mut screen, b"\x1b", ALTERNATE_SCREEN_LEAVE);
    }
    let text = screen.text();
    pty.finish();
    text
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn closing_a_transcript_resized_while_open_leaves_what_an_inline_resize_leaves() {
    const TEST: &str = "closing_a_transcript_resized_while_open_leaves_what_an_inline_resize_leaves";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let inline = without_elapsed_time(&inline_view_after_resizing(TEST, false));
    let restored = without_elapsed_time(&inline_view_after_resizing(TEST, true));
    assert!(
        inline.contains("<elapsed>"),
        "the inline view shows no settled turn footer:\n{inline}"
    );
    assert_eq!(
        restored, inline,
        "closing after a resize left a different inline view than resizing inline"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_reply_that_streamed_while_resized_and_open_is_shown_once_after_close() {
    const TEST: &str = "a_reply_that_streamed_while_resized_and_open_is_shown_once_after_close";
    const STREAMED: &str = "STREAMED_WHILE_OPEN with words enough to wrap at fifty columns";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let (provider, pty, mut screen) = start_wrapping(
        TEST,
        "full-transcript-resize-stream",
        vec![terminal_acceptance::Reply::HeldText(STREAMED)],
    );
    // One write, so the screen is open before the held reply's text lands.
    send_and_read_until(&pty, &mut screen, b"four\r\x0f", ALTERNATE_SCREEN_ENTER);
    screen.feed(&pty_harness::read_master_until(&pty.master, SCREEN_WAIT, |output| {
        pty_harness::contains(output, b"STREAMED_WHILE_OPEN")
    }));
    shrink(&pty, &mut screen);
    send_and_read_until(&pty, &mut screen, b"\x1b", ALTERNATE_SCREEN_LEAVE);
    provider.finish_held_request(4);
    screen.feed(&pty_harness::read_master_for(&pty.master, Duration::from_secs(1)));

    let text = screen.text();
    let rows: Vec<&str> = text.lines().collect();
    let (head, tail) = STREAMED.split_at(usize::from(NARROW_COLS));
    let starts = rows.iter().filter(|row| row.contains("STREAMED")).count();
    assert_eq!(starts, 1, "the streamed reply is not shown exactly once:\n{text}");
    let at = rows
        .iter()
        .position(|row| *row == head)
        .unwrap_or_else(|| panic!("the streamed reply did not wrap cleanly:\n{text}"));
    assert_eq!(
        rows.get(at + 1).copied(),
        Some(tail),
        "the streamed reply's second row is not clean:\n{text}"
    );
    // Any other row holding a piece of the reply is a leftover of a frame
    // painted for the old geometry.
    let pieces: Vec<&str> = (0..=STREAMED.len() - 8)
        .map(|start| &STREAMED[start..start + 8])
        .collect();
    for (number, row) in rows.iter().enumerate() {
        if number == at || number == at + 1 {
            continue;
        }
        assert!(
            !pieces.iter().any(|piece| row.contains(piece)),
            "row {} holds a leftover of the streamed reply:\n{text}",
            number + 1
        );
    }
    pty.finish();
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_question_arriving_while_the_full_transcript_is_open_takes_the_terminal() {
    const TEST: &str = "a_question_arriving_while_the_full_transcript_is_open_takes_the_terminal";
    const QUESTION: &str = "Which handoff answer?";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        terminal_acceptance::Reply::Text(REPLIES[0]),
        // Held long enough that Ctrl+O is certainly open when it lands.
        terminal_acceptance::Reply::DelayedTool {
            id: "question-handoff",
            name: "ask_user_question",
            arguments: serde_json::json!({"questions":[{
                "question": QUESTION,
                "options": [{"label": "HANDOFF_FIRST"}, {"label": "HANDOFF_SECOND"}],
            }]}),
            delay: Duration::from_secs(2),
        },
        terminal_acceptance::Reply::Text("AFTER_QUESTION_DONE"),
    ]);
    let profile = terminal_acceptance::Profile::new("full-transcript-question", Some(provider.url()), false);
    let pty = pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], WATCHDOG);
    let mut screen = Screen::new(&pty.startup);
    pty.submit("one");
    screen.feed(&pty.until(REPLIES[0]));
    screen.feed(&pty_harness::read_master_for(&pty.master, Duration::from_millis(500)));

    pty.submit("ask me the handoff question");
    let opened = send_and_read_until(&pty, &mut screen, b"\x0f", ALTERNATE_SCREEN_ENTER);
    assert!(
        screen.alternate() && screen.text().contains("ctrl+o close"),
        "Ctrl+O did not open the full transcript before the question: {}",
        String::from_utf8_lossy(&opened)
    );

    let handed_off = pty_harness::read_master_until(&pty.master, SCREEN_WAIT, |output| {
        pty_harness::contains(output, ALTERNATE_SCREEN_LEAVE) && pty_harness::contains(output, QUESTION.as_bytes())
    });
    screen.feed(&handed_off);
    screen.feed(&pty_harness::read_master_for(&pty.master, Duration::from_millis(500)));
    assert!(
        !screen.alternate(),
        "the question stayed hidden behind the full transcript: {}",
        String::from_utf8_lossy(&handed_off)
    );
    let text = screen.text();
    assert!(
        text.contains(QUESTION) && !text.contains("ctrl+o close"),
        "the inline view does not show the question:\n{text}"
    );

    // The answer reaches the question, not the closed transcript screen.
    pty_harness::write_master(&pty.master, b"2");
    pty.until("AFTER_QUESTION_DONE");
    let answer = pty_harness::tool_result(&provider.request(2), "question-handoff");
    assert!(
        answer.contains("HANDOFF_SECOND"),
        "the chosen answer did not reach the model: {answer}"
    );
    pty.finish();
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_question_that_closes_a_resized_transcript_survives_another_resize() {
    const TEST: &str = "a_question_that_closes_a_resized_transcript_survives_another_resize";
    const QUESTION: &str = "Which resize answer?";
    const WIDER_COLS: u16 = 64;
    const WIDER_ROWS: u16 = 20;
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let (provider, pty, mut screen) = start_wrapping(
        TEST,
        "full-transcript-resize-question",
        vec![
            // Held long enough that the screen is open and resized first.
            terminal_acceptance::Reply::DelayedTool {
                id: "resize-question",
                name: "ask_user_question",
                arguments: serde_json::json!({"questions":[{
                    "question": QUESTION,
                    "options": [{"label": "RESIZE_FIRST"}, {"label": "RESIZE_SECOND"}],
                }]}),
                delay: Duration::from_secs(3),
            },
            terminal_acceptance::Reply::Text("AFTER_RESIZE_QUESTION_DONE"),
        ],
    );
    // One write, so the screen is open before the held call lands.
    send_and_read_until(&pty, &mut screen, b"four\r\x0f", ALTERNATE_SCREEN_ENTER);
    assert!(screen.alternate(), "Ctrl+O did not open the full transcript");
    shrink(&pty, &mut screen);
    assert!(
        screen.alternate(),
        "the resize closed the full transcript before the question arrived"
    );

    let handed_off = pty_harness::read_master_until(&pty.master, SCREEN_WAIT, |output| {
        pty_harness::contains(output, ALTERNATE_SCREEN_LEAVE) && pty_harness::contains(output, QUESTION.as_bytes())
    });
    screen.feed(&handed_off);
    screen.feed(&pty_harness::read_master_for(&pty.master, Duration::from_millis(500)));
    let text = screen.text();
    assert!(
        !screen.alternate() && text.contains(QUESTION),
        "the question did not take the resized terminal:\n{text}"
    );
    assert_no_leftovers(&text, NARROW_COLS, "after the question closed the resized screen");

    // Resizing again with the question up repaints it at the new size.
    resize_to(&pty, &mut screen, WIDER_COLS, WIDER_ROWS);
    let text = screen.text();
    assert!(
        text.contains(QUESTION) && text.contains("RESIZE_SECOND"),
        "the question is gone after resizing with it open:\n{text}"
    );
    assert_no_leftovers(&text, WIDER_COLS, "after resizing with the question open");

    pty_harness::write_master(&pty.master, b"2");
    pty.until("AFTER_RESIZE_QUESTION_DONE");
    let answer = pty_harness::tool_result(&provider.request(4), "resize-question");
    assert!(
        answer.contains("RESIZE_SECOND"),
        "the chosen answer did not reach the model: {answer}"
    );
    pty.finish();
}

#[test]
fn views_a_second_apart_compare_equal_once_elapsed_time_is_removed() {
    let earlier = "THIRD_REPLY_DONE\n\n  0s (↑2 ↓4)\n• Thinking (1s)\n";
    let later = "THIRD_REPLY_DONE\n\n  1s (↑2 ↓4)\n• Thinking (1m2s)\n";
    assert_eq!(without_elapsed_time(earlier), without_elapsed_time(later));
    assert_eq!(
        without_elapsed_time("ask · model 3s5"),
        "ask · model 3s5",
        "only whole elapsed times are replaced"
    );
    assert!(turn_settled(earlier, "THIRD_REPLY_DONE"));
    assert!(!turn_settled("THIRD_REPLY_DONE\n• Thinking (1s)\n", "THIRD_REPLY_DONE"));
}
