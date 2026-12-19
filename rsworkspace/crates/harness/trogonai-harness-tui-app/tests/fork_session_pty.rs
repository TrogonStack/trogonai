//! PTY acceptance test for `/fork`: the menu lists the session's prompts,
//! picking one starts a new session holding only the turns before it, puts
//! the prompt back in the composer, and leaves the original session log
//! untouched. Skips when tmux is not installed, mirroring
//! `fresh_session_scrollback_pty.rs`.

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

const WAIT: Duration = Duration::from_secs(15);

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

    fn screen(&self) -> String {
        self.tmux(&["capture-pane", "-p", "-J", "-t", &self.pane])
    }

    fn wait_until(&self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; pane_dead={} screen:\n{}",
                self.format("#{pane_dead}"),
                self.tmux(&["capture-pane", "-p", "-J", "-S", "-", "-t", &self.pane])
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

fn session_logs(profile: &Profile) -> Vec<(String, PathBuf)> {
    let mut logs: Vec<_> = std::fs::read_dir(profile.home().join(".trogonai-agent/sessions"))
        .expect("the production TUI persisted its sessions")
        .map(|entry| entry.expect("session entry").path())
        .filter(|path| path.join("events.jsonl").is_file())
        .map(|path| {
            let id = path
                .file_name()
                .and_then(|name| name.to_str())
                .expect("a generated session id is text")
                .to_owned();
            (id, path.join("events.jsonl"))
        })
        .collect();
    logs.sort();
    logs
}

fn wait_for_session_count(trogonai: &TmuxTrogonai, profile: &Profile, count: usize) {
    trogonai.wait_until("the expected number of saved sessions", |_| {
        session_logs(profile).len() == count
    });
}

fn drive_three_turns(trogonai: &TmuxTrogonai, provider: &Provider) {
    for (index, prompt) in ["alpha question", "bravo question", "charlie question"]
        .into_iter()
        .enumerate()
    {
        trogonai.submit(prompt);
        let reply = ["REPLY_ONE", "REPLY_TWO", "REPLY_THREE"][index];
        trogonai.wait_for_screen("the reply", |screen| screen.contains(reply));
        trogonai.wait_for_screen("the turn's usage line", |screen| screen.matches("(↑").count() > index);
        assert_eq!(provider.request_count(), index + 1);
    }
}

fn three_turn_profile(label: &str) -> (Provider, Profile) {
    let provider = Provider::new(vec![
        Reply::Text("REPLY_ONE"),
        Reply::Text("REPLY_TWO"),
        Reply::Text("REPLY_THREE"),
        Reply::Text("REPLY_FORKED"),
    ]);
    let profile = Profile::new(label, Some(provider.url()), false);
    provider.retain_requests(&profile);
    (provider, profile)
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn fork_before_a_middle_prompt_keeps_earlier_turns_and_leaves_the_source_alone() {
    let (provider, profile) = three_turn_profile("fork-middle");
    let Some(trogonai) = TmuxTrogonai::start("fork-middle", profile.home(), false) else {
        return;
    };
    drive_three_turns(&trogonai, &provider);
    trogonai.wait_until("the source log to settle", |_| session_logs(&profile).len() == 1);
    let (source_id, source_log) = session_logs(&profile).remove(0);
    let source_before = std::fs::read(&source_log).expect("the source log is readable");

    trogonai.submit("/fork");
    trogonai.wait_for_screen("the fork menu", |screen| {
        screen.contains("alpha question") && screen.contains("bravo question") && screen.contains("charlie question")
    });
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "Up"]);
    trogonai.press_enter();
    trogonai.wait_for_screen("the chosen prompt back in the composer", |screen| {
        screen
            .lines()
            .any(|line| line.contains('┃') && line.contains("bravo question"))
    });
    trogonai.wait_for_screen("the original session's resume command", |screen| {
        screen.contains(&format!("--resume {source_id}"))
    });

    wait_for_session_count(&trogonai, &profile, 2);
    assert_eq!(
        std::fs::read(&source_log).expect("the source log is readable"),
        source_before,
        "forking never writes the source log"
    );
    let logs = session_logs(&profile);
    let (_, fork_log) = logs
        .iter()
        .find(|(id, _)| *id != source_id)
        .expect("the fork is a second session");
    let fork_events = std::fs::read_to_string(fork_log).expect("the fork log is readable");
    assert!(fork_events.contains("alpha question"));
    assert!(fork_events.contains("REPLY_ONE"));
    assert!(!fork_events.contains("bravo question"));
    assert!(!fork_events.contains("charlie question"));

    trogonai.press_enter();
    trogonai.wait_for_screen("the forked session's reply", |screen| screen.contains("REPLY_FORKED"));
    let request = provider.request(3);
    let history = request["messages"].to_string();
    assert!(history.contains("alpha question"));
    assert!(history.contains("REPLY_ONE"));
    assert!(history.contains("bravo question"));
    assert!(!history.contains("REPLY_TWO"));
    assert!(!history.contains("charlie question"));
}

fn stored_title(profile: &Profile, id: &str) -> Option<String> {
    let manifest = std::fs::read_to_string(
        profile
            .home()
            .join(".trogonai-agent/sessions")
            .join(id)
            .join("session.json"),
    )
    .expect("the session manifest is readable");
    serde_json::from_str::<serde_json::Value>(&manifest)
        .expect("the manifest is JSON")
        .get("title")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_fork_of_a_fork_keeps_one_fork_mark_and_leaves_both_sources_alone() {
    let provider = Provider::new(vec![
        Reply::Text("REPLY_ONE"),
        Reply::Text("REPLY_TWO"),
        Reply::Text("REPLY_THREE"),
        Reply::Text("REPLY_FORKED"),
        Reply::Text("REPLY_REFORKED"),
    ]);
    let profile = Profile::new("fork-of-fork", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let Some(trogonai) = TmuxTrogonai::start("fork-of-fork", profile.home(), false) else {
        return;
    };
    drive_three_turns(&trogonai, &provider);
    let (source_id, source_log) = session_logs(&profile).remove(0);
    let source_before = std::fs::read(&source_log).expect("the source log is readable");

    trogonai.submit("/fork");
    trogonai.wait_for_screen("the fork menu", |screen| {
        screen.contains("Fork from a prompt") && screen.contains("charlie question")
    });
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "Up"]);
    trogonai.press_enter();
    trogonai.wait_for_screen("the chosen prompt back in the composer", |screen| {
        screen
            .lines()
            .any(|line| line.contains('┃') && line.contains("bravo question"))
    });
    wait_for_session_count(&trogonai, &profile, 2);
    trogonai.press_enter();
    trogonai.wait_for_screen("the first fork's reply", |screen| screen.contains("REPLY_FORKED"));
    let (first_fork_id, first_fork_log) = session_logs(&profile)
        .into_iter()
        .find(|(id, _)| *id != source_id)
        .expect("the first fork is a second session");
    trogonai.wait_until("the first fork to save its reply", |_| {
        std::fs::read_to_string(&first_fork_log).is_ok_and(|log| log.contains("REPLY_FORKED"))
    });
    let first_fork_before = std::fs::read(&first_fork_log).expect("the first fork log is readable");

    trogonai.submit("/fork");
    trogonai.wait_for_screen("the second fork menu", |screen| {
        screen
            .lines()
            .filter(|line| line.contains("Fork from a prompt"))
            .count()
            == 1
            && screen.lines().any(|line| line.contains("> 2. bravo question"))
    });
    trogonai.press_enter();
    trogonai.wait_for_screen("the first fork's resume command", |screen| {
        screen.contains(&format!("--resume {first_fork_id}"))
    });
    wait_for_session_count(&trogonai, &profile, 3);

    assert_eq!(
        std::fs::read(&source_log).expect("the source log is readable"),
        source_before,
        "forking never writes the source log"
    );
    assert_eq!(
        std::fs::read(&first_fork_log).expect("the first fork log is readable"),
        first_fork_before,
        "forking a fork never writes the fork it was cut from"
    );
    let (second_fork_id, second_fork_log) = session_logs(&profile)
        .into_iter()
        .find(|(id, _)| *id != source_id && *id != first_fork_id)
        .expect("the second fork is a third session");
    let second_fork_events = std::fs::read_to_string(second_fork_log).expect("the second fork log is readable");
    assert!(second_fork_events.contains("alpha question"));
    assert!(!second_fork_events.contains("bravo question"));

    assert_eq!(
        stored_title(&profile, &first_fork_id).as_deref(),
        Some("alpha question (fork)")
    );
    assert_eq!(
        stored_title(&profile, &second_fork_id).as_deref(),
        Some("alpha question (fork)"),
        "a fork of a fork carries one mark"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn fork_before_the_first_prompt_starts_an_empty_session() {
    let (provider, profile) = three_turn_profile("fork-first");
    let Some(trogonai) = TmuxTrogonai::start("fork-first", profile.home(), false) else {
        return;
    };
    drive_three_turns(&trogonai, &provider);
    trogonai.submit("/fork");
    trogonai.wait_for_screen("the fork menu", |screen| {
        screen.contains("alpha question") && screen.contains("charlie question")
    });
    for _ in 0..5 {
        trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "Up"]);
    }
    trogonai.press_enter();
    trogonai.wait_for_screen("the first prompt back in the composer", |screen| {
        screen
            .lines()
            .any(|line| line.contains('┃') && line.contains("alpha question"))
    });
    trogonai.press_enter();
    trogonai.wait_for_screen("the forked session's reply", |screen| screen.contains("REPLY_FORKED"));
    let history = provider.request(3)["messages"].to_string();
    assert!(history.contains("alpha question"));
    assert!(!history.contains("REPLY_ONE"));
    assert!(!history.contains("bravo question"));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn escape_closes_the_fork_menu_without_forking() {
    let (provider, profile) = three_turn_profile("fork-escape");
    let Some(trogonai) = TmuxTrogonai::start("fork-escape", profile.home(), false) else {
        return;
    };
    drive_three_turns(&trogonai, &provider);
    trogonai.submit("/fork");
    trogonai.wait_for_screen("the fork menu", |screen| {
        screen.contains("alpha question") && screen.contains("charlie question")
    });
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "Escape"]);
    trogonai.wait_for_screen("the menu closed", |screen| {
        screen.lines().filter(|line| line.contains("alpha question")).count() <= 1
    });
    sleep(Duration::from_millis(300));
    assert_eq!(session_logs(&profile).len(), 1, "Esc forks nothing");
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn fork_with_no_prompts_says_there_is_nothing_to_fork() {
    let (_provider, profile) = three_turn_profile("fork-empty");
    let Some(trogonai) = TmuxTrogonai::start("fork-empty", profile.home(), false) else {
        return;
    };
    trogonai.submit("/fork");
    trogonai.wait_for_screen("the notice", |screen| screen.contains("nothing to fork yet"));
}
