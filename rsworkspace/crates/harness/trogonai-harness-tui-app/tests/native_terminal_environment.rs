//! Standard terminal environment values have consistent entry behavior.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]
#[path = "support/tui_binary.rs"]
mod tui_binary;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use trogonai_harness_host_native::pty;

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests as terminal_acceptance;

fn help(no_color: Option<&str>) -> Vec<u8> {
    let pty = pty::open_pty().unwrap();
    let mut command = Command::new(tui_binary::path());
    command
        .arg("help")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "xterm-256color")
        .stdin(Stdio::null())
        .stdout(Stdio::from(pty.slave))
        .stderr(Stdio::null());
    if let Some(value) = no_color {
        command.env("NO_COLOR", value);
    }
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + pty_harness::HANG_GUARD;
    let mut output = Vec::new();
    loop {
        output.extend(pty_harness::read_master_for(&pty.master, Duration::from_millis(20)));
        if let Some(status) = child.try_wait().unwrap() {
            output.extend(pty_harness::read_master_for(&pty.master, Duration::from_millis(20)));
            assert!(status.success());
            break output;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("help failed to finish");
        }
    }
}
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
#[test]
fn empty_no_color_does_not_disable_help_color_but_nonempty_zero_does() {
    for (value, colored) in [(None, true), (Some(""), true), (Some("0"), false), (Some("1"), false)] {
        let output = help(value);
        assert!(!output.is_empty());
        assert_eq!(
            output.windows(2).any(|w| w == b"\x1b["),
            colored,
            "NO_COLOR={value:?}: {}",
            String::from_utf8_lossy(&output)
        );
    }
}
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
#[test]
fn dumb_terminal_refuses_interactive_entry_before_terminal_output() {
    let profile = terminal_acceptance::Profile::new("native-dumb-terminal", None, false);
    // Absolute, because Bazel's path does not resolve from the workspace.
    let output = Command::new(terminal_acceptance::agent_binary())
        .arg("tui")
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "dumb")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .current_dir(profile.workspace())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("TERM=dumb"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.stdout.contains(&0x1b));
    assert!(!output.stderr.contains(&0x1b));
}

#[cfg_attr(
    trogonai_ignore_terminal_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set at build time, or the tool components are missing; run mise run harness:file-tool-components"
)]
#[test]
fn no_color_tui_commits_monochrome_cells_and_keeps_emphasis() {
    const TEST: &str = "no_color_tui_commits_monochrome_cells_and_keeps_emphasis";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("native-no-color", Some(provider.url()), false);
    let pty = pty_harness::AcceptancePty::start_with_environment(TEST, &profile, &["tui"], &[("NO_COLOR", "1")]);
    let mut bytes = pty.startup.clone();
    pty.submit("/settings");
    bytes.extend(pty_harness::read_master_for(&pty.master, Duration::from_millis(500)));
    let mut grid = trogonai_harness_terminal::engine::Grid::new(80, 24).unwrap();
    grid.feed(&bytes).expect("actual native frame parses");
    let mut emphasized = false;
    let mut occupied = 0;
    for row in 1..=24 {
        for col in 1..=80 {
            let cell = grid.cell_at(row, col).unwrap();
            if cell.codepoint != ' ' {
                occupied += 1;
            }
            assert_eq!(
                cell.style.fg,
                trogonai_harness_terminal::engine::Color::Default,
                "foreground row{row} col{col}"
            );
            assert_eq!(
                cell.style.bg,
                trogonai_harness_terminal::engine::Color::Default,
                "background row{row} col{col}"
            );
            emphasized |= cell.style.flags.bold || cell.style.flags.underline || cell.style.flags.reverse;
        }
    }
    assert!(occupied > 20, "the real application painted content");
    assert!(emphasized, "monochrome presentation retains non-color emphasis");
    pty.finish();
}
