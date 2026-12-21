//! The whole native composition, started with a configured provider whose key is unset.

use super::*;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::net::TcpListener;
use std::time::Instant;

use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput, TerminalInputError, TerminalPoll};
use trogonai_harness_host::terminal_output::CapturingTerminalOutput;
use trogonai_harness_terminal::engine::Grid;

const COLUMNS: u16 = 160;
const ROWS: u16 = 40;
const DRAFT: &str = "rename the parser module";
const REFUSAL: &str =
    "Provider local has no key. Set LOCAL_PROVIDER_KEY, or save a key with trogonai-agent setup local.";

/// The rows a terminal shows after everything written to `output`.
fn screen(output: &CapturingTerminalOutput) -> (Vec<String>, String) {
    let mut grid = Grid::new(COLUMNS, ROWS).expect("valid terminal size");
    grid.feed(&output.written())
        .expect("the app writes valid terminal output");
    let row = |row| {
        let mut text = String::new();
        grid.row_text_trimmed(row, &mut text);
        text
    };
    ((1..=ROWS).map(row).collect(), row(grid.cursor_row()))
}

/// A person who submits [`DRAFT`] once startup has settled that no key is
/// stored, reads the answer, and leaves with Ctrl-C.
///
/// Submitting earlier would be admitted to wait for that read. Every wait
/// ends at `deadline`, so a missing answer fails the test's assertions
/// instead of hanging it.
struct PromptThenLeave<'a> {
    trace: &'a Path,
    output: &'a CapturingTerminalOutput,
    deadline: Instant,
    step: Cell<Step>,
    pending: RefCell<VecDeque<u8>>,
    answered: RefCell<Option<(Vec<String>, String)>>,
}

#[derive(Clone, Copy)]
enum Step {
    AwaitResolution,
    AwaitAnswer,
    Left,
}

impl PromptThenLeave<'_> {
    fn advance(&self) {
        let expired = Instant::now() >= self.deadline;
        match self.step.get() {
            Step::AwaitResolution => {
                let resolved = std::fs::read_to_string(self.trace)
                    .is_ok_and(|trace| trace.contains("event=stored_credential_resolved found=false"));
                if resolved {
                    self.pending.borrow_mut().extend(DRAFT.bytes().chain(*b"\r"));
                    self.step.set(Step::AwaitAnswer);
                } else if expired {
                    self.step.set(Step::Left);
                }
            }
            Step::AwaitAnswer => {
                let (rows, cursor_row) = screen(self.output);
                let answered = rows.iter().any(|row| row.contains(REFUSAL)) && cursor_row.contains(DRAFT);
                if answered || expired {
                    *self.answered.borrow_mut() = Some((rows, cursor_row));
                    // The first press clears the draft; the next two leave.
                    self.pending.borrow_mut().extend(*b"\x03\x03\x03");
                    self.step.set(Step::Left);
                }
            }
            Step::Left => {}
        }
    }
}

impl TerminalInput for PromptThenLeave<'_> {
    fn poll_input(&self, timeout: PollTimeout) -> Result<TerminalPoll, TerminalInputError> {
        // An immediate poll can come from the middle of a frame's work.
        if self.pending.borrow().is_empty() && timeout != PollTimeout::Immediate {
            self.advance();
        }
        if !self.pending.borrow().is_empty() {
            return Ok(TerminalPoll::readable());
        }
        if matches!(self.step.get(), Step::Left) {
            return Ok(TerminalPoll::hung_up());
        }
        let wait = Duration::from_millis(10);
        match timeout {
            PollTimeout::Immediate => {}
            PollTimeout::Until(limit) => std::thread::sleep(limit.min(wait)),
            PollTimeout::Forever => std::thread::sleep(wait),
        }
        Ok(TerminalPoll::default())
    }

    fn read(&self, out: &mut [u8]) -> Result<usize, TerminalInputError> {
        let mut pending = self.pending.borrow_mut();
        let count = out.len().min(pending.len());
        for (slot, byte) in out.iter_mut().zip(pending.drain(..count)) {
            *slot = byte;
        }
        Ok(count)
    }
}

/// Submitting a prompt for a configured provider whose key is unset names
/// the key and how to save one, leaves the prompt in the input box rather
/// than showing it as started, and sends the provider nothing.
#[test]
fn a_prompt_without_the_configured_providers_key_is_refused_before_it_starts() {
    let home = std::env::temp_dir().join(format!(
        "trogonai-tui-missing-key-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(home.join("workspace")).expect("a fresh temp HOME directory can be created");
    let home = home.canonicalize().expect("the scratch HOME was just created");
    let trace = home.join("trace.log");
    let provider = TcpListener::bind("127.0.0.1:0").expect("a loopback port is free");
    provider
        .set_nonblocking(true)
        .expect("the listener can be asked without waiting");
    let address = provider.local_addr().expect("the listener is bound");
    let profile = home.join(Profile::DIR_NAME);
    let settings = profile.join("settings.json");
    std::fs::create_dir(&profile).expect("the profile directory can be created");
    std::fs::write(
        &settings,
        serde_json::json!({
            "context": false,
            "session_titles": false,
            "provider": "local",
            "models": {"local": "local/model"},
            "providers": {"local": {
                "protocol": "openai-chat-completions",
                "base_url": format!("http://{address}/v1"),
                "auth": {"type": "bearer", "env": "LOCAL_PROVIDER_KEY"},
                "tool_choice_mode": "send"
            }}
        })
        .to_string(),
    )
    .expect("the settings can be written");
    // The profile is refused when its group can write to it, as a umask of 002 allows.
    #[cfg(unix)]
    for (path, mode) in [(&profile, 0o700), (&settings, 0o600)] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("the profile can be made private");
    }
    let machine = Machine::over(
        Arc::new(environment(&[
            ("HOME", home.to_str().expect("a temp path is utf8")),
            ("PATH", "/usr/bin:/bin"),
            ("SHELL", "/bin/sh"),
            ("TERM", "xterm-256color"),
            // Detecting the theme reads the terminal's reply from the input.
            ("TROGONAI_AGENT_THEME", "dark"),
            ("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1"),
            ("TROGONAI_AGENT_AUTO_UPGRADE", "0"),
            ("TROGONAI_AGENT_TRACE_LOG", trace.to_str().expect("a temp path is utf8")),
            ("TROGONAI_AGENT_TRACE_SCOPES", "auth"),
        ])),
        home.join("workspace"),
        SystemEntropy::open().expect("entropy opens"),
        Arc::new(RecordingAcpStreams::default()),
    );
    let output = CapturingTerminalOutput::new();
    let input = PromptThenLeave {
        trace: &trace,
        output: &output,
        deadline: Instant::now() + Duration::from_secs(60),
        step: Cell::new(Step::AwaitResolution),
        pending: RefCell::default(),
        answered: RefCell::default(),
    };

    let code = run_native_interactive(
        InteractiveLaunch::default(),
        &machine,
        &trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode,
        &input,
        &output,
        &trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
            trogonai_harness_types::WindowSize::new(ROWS, COLUMNS).expect("valid terminal size"),
        ),
        &trogonai_harness_host::NoTerminalTitle,
    );

    let traced = std::fs::read_to_string(&trace).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&home);
    let (rows, cursor_row) = input
        .answered
        .take()
        .unwrap_or_else(|| panic!("startup never settled that no key is stored: {traced:?}"));
    let shown = rows.join("\n");
    assert!(
        rows.iter().any(|row| row.contains(REFUSAL)),
        "the refusal names the key: {shown}"
    );
    assert!(cursor_row.contains(DRAFT), "the prompt stays in the input box: {shown}");
    assert_eq!(
        shown.matches(DRAFT).count(),
        1,
        "the prompt is not also shown as started: {shown}"
    );
    assert_eq!(
        provider.accept().map(drop).map_err(|error| error.kind()),
        Err(std::io::ErrorKind::WouldBlock),
        "the provider gets no request"
    );
    assert_eq!(code, 0, "the session ends without an error");
}
