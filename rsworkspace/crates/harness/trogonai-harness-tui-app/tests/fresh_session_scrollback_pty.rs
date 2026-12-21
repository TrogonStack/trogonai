//! PTY regression tests for `/new`, `/clear`, and `/reset` while an earlier
//! session is still live: the scrollback must survive a fresh-session
//! transition exactly once, and a worker still answering an active turn
//! must not go on to route its reply, or a queued prompt behind it, into
//! the session that replaced it. Skips when tmux is not installed, mirroring
//! `tmux_reset_pty.rs`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "support/tui_binary.rs"]
mod tui_binary;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance::{Profile, Provider, Reply};
use terminal_acceptance_tests as terminal_acceptance;

const WAIT: Duration = Duration::from_secs(10);
/// Comfortably above [`trogonai_harness_core::app_session_runtime::LIVE_SESSION_WORKER_CANCEL_TIMEOUT`]
/// (5s), so a bounded wait that actually completes always fits inside it,
/// while still catching a transition that never bounds itself.
const CANCEL_WAIT_BOUND: Duration = Duration::from_secs(8);

/// A tmux server nobody else talks to, running `trogonai-agent tui` in its only window.
/// Unlike `tmux_reset_pty.rs`'s own harness, the `$HOME` can be supplied by
/// the caller (e.g. a [`Profile`] wired to a fake provider) instead of
/// always being a disposable scratch directory this struct owns.
struct TmuxTrogonai {
    socket: PathBuf,
    home: PathBuf,
    owns_home: bool,
    pane: String,
}

impl TmuxTrogonai {
    fn start(label: &str, home: &Path, owns_home: bool) -> Option<Self> {
        if Command::new("tmux").arg("-V").output().is_err() {
            eprintln!("SKIPPED: tmux is not installed");
            return None;
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the clock is after 1970")
            .as_nanos();
        let unique = format!("{label}-{}-{stamp}", std::process::id());
        let socket = PathBuf::from(format!("/tmp/trogonai-tmux-{unique}"));
        let config = home.join("tmux.conf");
        std::fs::write(&config, "set -g remain-on-exit on\nset -g status off\n")
            .expect("the isolated tmux configuration is writable");
        let workspace = home.join("workspace");
        std::fs::create_dir_all(&workspace).expect("a scratch workspace is writable");
        let mut server = Self {
            socket,
            home: home.to_path_buf(),
            owns_home,
            pane: String::new(),
        };
        let home_env = format!("HOME={}", server.home.display());
        server.tmux(&[
            "-f",
            &config.to_string_lossy(),
            "new-session",
            "-d",
            "-x",
            "120",
            "-y",
            "40",
            "-c",
            &workspace.to_string_lossy(),
            "-e",
            &home_env,
            "-e",
            "TROGONAI_AGENT_AUTO_UPGRADE=0",
            "-e",
            "TROGONAI_AGENT_DISABLE_KEYCHAIN=1",
            "-e",
            "TERM=xterm-256color",
            &format!("{} tui", tui_binary::path()),
        ]);
        server.pane = server.tmux(&["display-message", "-p", "#{pane_id}"]);
        server.wait_for_screen("the composer", |screen| screen.contains('┃'));
        Some(server)
    }

    fn tmux(&self, args: &[&str]) -> String {
        let output = Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .args(args)
            .env_remove("TMUX")
            .output()
            .expect("tmux runs");
        assert!(
            output.status.success(),
            "tmux {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn format(&self, format: &str) -> String {
        self.tmux(&["display-message", "-p", "-t", &self.pane, format])
    }

    /// The pane's visible screen plus its full scrollback, with wrapped
    /// terminal lines joined back into one logical line each.
    fn full_history(&self) -> String {
        self.tmux(&["capture-pane", "-p", "-J", "-S", "-", "-t", &self.pane])
    }

    fn screen(&self) -> String {
        self.tmux(&["capture-pane", "-p", "-J", "-t", &self.pane])
    }

    fn history_size(&self) -> u32 {
        self.format("#{history_size}").parse().expect("tmux reports a number")
    }

    fn wait_until(&self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; pane_dead={} screen:\n{}",
                self.format("#{pane_dead}"),
                self.screen()
            );
            sleep(Duration::from_millis(20));
        }
    }

    fn wait_for_screen(&self, what: &str, mut done: impl FnMut(&str) -> bool) {
        self.wait_until(what, |tmux| done(&tmux.screen()));
    }

    fn type_draft(&self, draft: &str) {
        self.tmux(&["send-keys", "-t", &self.pane, "-l", draft]);
        self.wait_for_screen("the draft", |screen| screen.contains(draft));
    }

    fn press_enter(&self) {
        self.tmux(&["send-keys", "-t", &self.pane, "Enter"]);
    }

    fn submit(&self, draft: &str) {
        self.type_draft(draft);
        self.press_enter();
    }

    /// Writes bytes straight to the pane's terminal device from outside,
    /// bypassing tmux's own key parsing so a split multi-byte UTF-8 codepoint
    /// or a bracketed-paste escape sequence arrives exactly as given, byte
    /// for byte, in as many writes as the caller makes.
    fn write_raw(&self, bytes: &[u8]) {
        let tty = self.format("#{pane_tty}");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&tty)
            .and_then(|mut terminal| std::io::Write::write_all(&mut terminal, bytes))
            .expect("the pane's terminal is writable");
    }

    /// Clears the composer line without submitting it (Ctrl-U).
    fn clear_draft(&self) {
        self.tmux(&["send-keys", "-t", &self.pane, "C-u"]);
        self.wait_for_screen("an empty composer", |screen| {
            screen.lines().any(|line| line.trim_end() == "┃")
        });
    }

    fn assert_alive(&self) {
        assert_eq!(
            self.format("#{pane_dead}"),
            "0",
            "trogonai-agent survives the transition"
        );
    }
}

impl Drop for TmuxTrogonai {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .arg("kill-server")
            .output();
        let _ = std::fs::remove_file(&self.socket);
        if self.owns_home {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }
}

fn scratch_home(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_nanos();
    let home = std::env::temp_dir().join(format!(
        "trogonai-fresh-session-home-{label}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(home.join(".trogonai-agent")).expect("a scratch profile is writable");
    std::fs::write(
        home.join(".trogonai-agent/settings.json"),
        r#"{"context":false,"session_titles":false,"permission_mode":"ask","notifications":{"turn_end":false,"attention_required":false,"max":false}}"#,
    )
    .expect("scratch settings are writable");
    home.canonicalize().expect("the scratch home exists")
}

/// The line `/help` renders, unique enough in the composer/transcript that
/// counting its occurrences across the full scrollback tells apart "printed
/// once per `/help`" from "duplicated by the fresh-session transition".
const HELP_MARKER: &str = "/help /clear /new /reset /resume";

/// Acceptance bullet 1: `/new` preserves each previously visible transcript
/// row exactly once; no duplicate scrollback after the transition.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn new_preserves_prior_transcript_exactly_once_with_no_duplication() {
    let home = scratch_home("scrollback");
    let Some(trogonai) = TmuxTrogonai::start("scrollback", &home, true) else {
        return;
    };

    const HELP_CALLS: usize = 5;
    for call in 1..=HELP_CALLS {
        trogonai.submit("/help");
        trogonai.wait_until("this call's help output", |trogonai| {
            trogonai.full_history().matches(HELP_MARKER).count() >= call
        });
    }
    let history_before = trogonai.history_size();
    let occurrences_before = trogonai.full_history().matches(HELP_MARKER).count();
    assert_eq!(
        occurrences_before, HELP_CALLS,
        "each /help call must render its own, undeduplicated copy before /new"
    );

    trogonai.submit("/new");
    // Commands run in order, so this copy rendering proves /new has landed.
    trogonai.submit("/help");
    trogonai.wait_until("the help output after /new", |trogonai| {
        trogonai.full_history().matches(HELP_MARKER).count() > HELP_CALLS
    });

    trogonai.assert_alive();
    assert!(
        trogonai.history_size() >= history_before,
        "/new must not clear the native terminal scrollback (before={history_before}, after={})",
        trogonai.history_size()
    );
    let occurrences_after = trogonai.full_history().matches(HELP_MARKER).count();
    assert_eq!(
        occurrences_after,
        HELP_CALLS + 1,
        "/new must not duplicate or drop any previously visible /help output"
    );
}

/// Acceptance bullets 2 and 3: an active turn's worker must be cancelled and
/// awaited, bounded, before `/new` replaces session state, so neither its
/// reply nor a prompt behind it is routed into the session that replaces it,
/// and a resize that lands during that bounded wait must not corrupt the
/// transition.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn new_during_an_active_turn_bounds_the_wait_and_starts_a_clean_session() {
    let provider = Provider::new(vec![
        Reply::PendingStream("TROGONAI_FRESH_SESSION_PENDING"),
        Reply::Text("TROGONAI_FRESH_SESSION_RECOVERED"),
    ]);
    let profile = Profile::new("fresh-session-cancel", Some(provider.url()), false);
    provider.retain_requests(&profile);

    let Some(trogonai) = TmuxTrogonai::start("fresh-session-cancel", profile.home(), false) else {
        return;
    };

    trogonai.submit("Describe the bounded fresh-session cancellation probe.");
    trogonai.wait_for_screen("the active turn to start streaming", |screen| {
        screen.contains("TROGONAI_FRESH_SESSION_PENDING")
    });
    assert!(
        !provider.stream_disconnected(),
        "the fake provider stream must still be open before /new"
    );

    let started = Instant::now();
    trogonai.submit("/new");

    // Fire a resize while the worker-cancel wait is in flight: the
    // transition must still land, bounded, with the pane intact. Rust's
    // append-only rendering has no partial scrollback-handoff state for a
    // resize to catch mid-flight the way upstream's explicit row-migration
    // state machine does, so this is checking survival and a bounded
    // outcome, not a byte-for-byte replay of the upstream race.
    trogonai.tmux(&["resize-window", "-t", &trogonai.pane, "-x", "100", "-y", "32"]);

    trogonai.wait_until("the provider stream to be disconnected by cancellation", |_| {
        provider.stream_disconnected()
    });
    assert!(
        started.elapsed() < CANCEL_WAIT_BOUND,
        "the worker-cancel wait took {:?}, past the bounded timeout",
        started.elapsed()
    );
    trogonai.assert_alive();

    trogonai.wait_for_screen("the composer after the fresh session starts", |screen| {
        screen.contains('┃')
    });

    trogonai.submit("Finish the next turn in the fresh session.");
    trogonai.wait_for_screen("the next turn's reply", |screen| {
        screen.contains("TROGONAI_FRESH_SESSION_RECOVERED")
    });

    assert_eq!(
        provider.requests().len(),
        2,
        "the cancelled turn must not retry, and /new must not block a new one"
    );
    let next_request = provider.request(1);
    let messages = next_request["messages"]
        .as_array()
        .expect("the fresh session's request carries a message history");
    assert!(
        messages.iter().all(|message| {
            message["content"]
                .as_str()
                .is_none_or(|content| !content.contains("bounded fresh-session cancellation probe"))
        }),
        "the fresh session's first request must not carry the old session's prompt: {messages:?}"
    );
}

/// Acceptance bullet 3's "deferred UTF-8/paste deliveries" clause: a
/// terminal byte sequence still being assembled when `/new` fires (a split
/// multi-byte UTF-8 codepoint, or a bracketed paste never reached by its own
/// end marker) must settle without corruption and without any of it being
/// smuggled into the fresh session's first submitted turn, while the whole
/// transition still completes in bounded time.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn new_during_an_active_turn_settles_split_utf8_and_a_pending_paste_without_leaking_into_the_fresh_session() {
    let provider = Provider::new(vec![
        Reply::PendingStream("TROGONAI_FRESH_SESSION_PENDING"),
        Reply::Text("TROGONAI_FRESH_SESSION_RECOVERED"),
    ]);
    let profile = Profile::new("fresh-session-paste", Some(provider.url()), false);
    provider.retain_requests(&profile);

    let Some(trogonai) = TmuxTrogonai::start("fresh-session-paste", profile.home(), false) else {
        return;
    };

    trogonai.submit("Describe the bounded fresh-session paste probe.");
    trogonai.wait_for_screen("the active turn to start streaming", |screen| {
        screen.contains("TROGONAI_FRESH_SESSION_PENDING")
    });

    let started = Instant::now();
    trogonai.submit("/new");

    // Land while the bounded worker-cancel wait is in flight: a bracketed
    // paste's opening marker and body with no closing marker yet, and a
    // 2-byte UTF-8 codepoint ('e' with an acute accent, 0xC3 0xA9) split
    // across two separate writes the way two short reads would split it.
    // tmux's own `send-keys` interprets escapes and multi-byte text, so
    // these go straight to the pane's terminal device instead.
    trogonai.write_raw(b"\x1b[200~PENDING_PASTE_");
    trogonai.write_raw(&[0xC3]);
    trogonai.write_raw(&[0xA9]);
    trogonai.write_raw(b"_BODY\x1b[201~");

    trogonai.wait_until("the provider stream to be disconnected by cancellation", |_| {
        provider.stream_disconnected()
    });
    assert!(
        started.elapsed() < CANCEL_WAIT_BOUND,
        "the worker-cancel wait took {:?}, past the bounded timeout",
        started.elapsed()
    );
    trogonai.assert_alive();
    trogonai.wait_for_screen("the composer after the fresh session starts", |screen| {
        screen.contains('┃')
    });

    let settled = trogonai.screen();
    assert!(
        !settled.contains('\u{FFFD}'),
        "a split UTF-8 codepoint must decode cleanly, not fall back to a replacement character:\n{settled}"
    );

    trogonai.clear_draft();
    trogonai.submit("Finish the next turn in the fresh session.");
    trogonai.wait_for_screen("the next turn's reply", |screen| {
        screen.contains("TROGONAI_FRESH_SESSION_RECOVERED")
    });

    assert_eq!(
        provider.requests().len(),
        2,
        "the cancelled turn must not retry, and /new must not block a new one"
    );
    let next_request = provider.request(1);
    let messages = next_request["messages"]
        .as_array()
        .expect("the fresh session's request carries a message history");
    assert!(
        messages.iter().all(|message| {
            message["content"]
                .as_str()
                .is_none_or(|content| !content.contains("PENDING_PASTE_") && !content.contains('\u{e9}'))
        }),
        "a paste or split codepoint delivered during the transition must not reach \
         the fresh session's first submitted turn: {messages:?}"
    );
}
