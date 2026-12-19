//! The interactive binary resizing inside a real tmux server on its own
//! socket, with tmux as the terminal. Skips when tmux is not installed.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "support/tui_binary.rs"]
mod tui_binary;

use std::path::PathBuf;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const WAIT: Duration = Duration::from_secs(10);
const DELAYED_MODE_EXIT_GRACE: Duration = Duration::from_millis(250);

/// A tmux server nobody else talks to, running `trogonai-agent tui` in its only window,
/// with a disposable `$HOME`. The server and home are removed on drop.
struct TmuxTrogonai {
    socket: PathBuf,
    home: PathBuf,
    pane: String,
}

impl TmuxTrogonai {
    fn start(label: &str) -> Option<Self> {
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
        let home = std::env::temp_dir().join(format!("trogonai-tmux-home-{unique}"));
        std::fs::create_dir_all(home.join(".trogonai-agent")).expect("a scratch profile is writable");
        std::fs::create_dir_all(home.join("workspace")).expect("a scratch workspace is writable");
        let home = home.canonicalize().expect("the scratch home exists");
        std::fs::write(
            home.join(".trogonai-agent/settings.json"),
            r#"{"context":false,"session_titles":false,"permission_mode":"ask","notifications":{"turn_end":false,"attention_required":false,"max":false}}"#,
        )
        .expect("scratch settings are writable");
        let config = home.join("tmux.conf");
        std::fs::write(&config, "set -g remain-on-exit on\nset -g status off\n")
            .expect("the isolated tmux configuration is writable");
        let mut server = Self {
            socket,
            home,
            pane: String::new(),
        };
        let workspace = server.home.join("workspace");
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
        self.tmux(&["capture-pane", "-p", "-t", &self.pane])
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

    /// Scrolls rows into the pane's history by writing to its terminal from
    /// outside, so the history only exists after trogonai has started.
    fn fill_history(&self) {
        let tty = self.format("#{pane_tty}");
        let rows: String = (1..=300).map(|row| format!("{row}\r\n")).collect();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&tty)
            .and_then(|mut terminal| std::io::Write::write_all(&mut terminal, rows.as_bytes()))
            .expect("the pane's terminal is writable");
        self.wait_until("the pane to scroll", |tmux| tmux.history_size() > 0);
    }

    /// Waits for the reset frame the resize causes to have cleared the pane.
    fn wait_for_reset(&self) {
        self.wait_until("the resize reset", |tmux| tmux.history_size() == 0);
        sleep(DELAYED_MODE_EXIT_GRACE);
    }

    fn assert_alive(&self) {
        assert_eq!(self.format("#{pane_dead}"), "0", "trogonai-agent survives the resize");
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
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn assert_draft_intact(trogonai: &TmuxTrogonai, draft: &str) {
    trogonai.wait_for_screen("the draft after the reset", |screen| {
        screen.lines().any(|line| line.contains(&format!("┃ {draft}")))
    });
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_resize_in_copy_mode_keeps_the_pane_in_copy_mode_and_the_draft_intact() {
    let Some(trogonai) = TmuxTrogonai::start("copy") else {
        return;
    };
    let draft = "draft survives copy-mode";
    trogonai.type_draft(draft);
    trogonai.fill_history();
    trogonai.tmux(&["copy-mode", "-t", &trogonai.pane]);
    assert_eq!(trogonai.format("#{pane_mode}"), "copy-mode");

    trogonai.tmux(&["resize-window", "-t", &trogonai.pane, "-x", "100", "-y", "32"]);
    trogonai.wait_for_reset();

    trogonai.assert_alive();
    assert_eq!(trogonai.format("#{pane_mode}"), "copy-mode");
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "-X", "cancel"]);
    trogonai.wait_until("copy mode to end", |tmux| tmux.format("#{pane_in_mode}") == "0");
    assert_draft_intact(&trogonai, draft);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_chooser_zoom_keeps_the_chooser_open_and_the_draft_intact() {
    let Some(trogonai) = TmuxTrogonai::start("chooser") else {
        return;
    };
    trogonai.tmux(&["split-window", "-v", "-d", "-t", &trogonai.pane, "sleep 120"]);
    trogonai.wait_until("the split to shrink the pane", |tmux| {
        tmux.format("#{pane_height}") != "40"
    });
    let draft = "draft survives choose-tree";
    trogonai.type_draft(draft);
    trogonai.fill_history();

    trogonai.tmux(&["choose-tree", "-Zs", "-t", &trogonai.pane]);
    assert_eq!(trogonai.format("#{window_zoomed_flag}"), "1");
    trogonai.wait_for_reset();

    trogonai.assert_alive();
    assert_eq!(trogonai.format("#{pane_mode}"), "tree-mode");
    assert_draft_intact(&trogonai, draft);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_resize_outside_any_mode_clears_the_pane_history_and_keeps_the_draft() {
    let Some(trogonai) = TmuxTrogonai::start("plain") else {
        return;
    };
    let draft = "draft survives a plain resize";
    trogonai.type_draft(draft);
    trogonai.fill_history();

    trogonai.tmux(&["resize-window", "-t", &trogonai.pane, "-x", "100", "-y", "32"]);
    trogonai.wait_for_reset();

    trogonai.assert_alive();
    assert_eq!(trogonai.format("#{pane_in_mode}"), "0");
    assert_eq!(trogonai.history_size(), 0);
    assert_draft_intact(&trogonai, draft);
}
