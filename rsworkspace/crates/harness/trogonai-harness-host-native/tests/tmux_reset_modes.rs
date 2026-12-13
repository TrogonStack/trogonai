//! The resize reset against a real tmux server on its own socket.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::thread::sleep;
use std::time::{Duration, Instant};

use futures_executor::block_on;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::process::{Command, ProcessError, ProcessOutput, ProcessSpawn};
use trogonai_harness_host::terminal_output::CapturingTerminalOutput;
use trogonai_harness_host::tmux_reset::clear_tmux_screen_and_history;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host_native::{BlockingTimer, NativeProcessSpawn};

/// A tmux server nobody else talks to, killed when the test ends.
struct IsolatedTmux {
    socket: PathBuf,
}

impl IsolatedTmux {
    fn start(label: &str) -> Option<Self> {
        if StdCommand::new("tmux").arg("-V").output().is_err() {
            eprintln!("SKIPPED: tmux is not installed");
            return None;
        }
        let socket = PathBuf::from(format!("/tmp/trogonai-tmux-{label}-{}", std::process::id()));
        let server = Self { socket };
        server.tmux(&["-f", "/dev/null", "new-session", "-d", "-x", "80", "-y", "24", "sh"]);
        Some(server)
    }

    fn tmux(&self, args: &[&str]) -> String {
        let output = StdCommand::new("tmux")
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

    fn pane(&self) -> String {
        self.tmux(&["display-message", "-p", "#{pane_id}"])
    }

    fn pane_value(&self, pane: &str, format: &str) -> String {
        self.tmux(&["display-message", "-p", "-t", pane, format])
    }

    fn fill_history(&self, pane: &str) {
        self.tmux(&["send-keys", "-t", pane, "seq 1 300", "Enter"]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.history_size(pane) == 0 {
            assert!(Instant::now() < deadline, "the pane never scrolled");
            sleep(Duration::from_millis(20));
        }
    }

    fn history_size(&self, pane: &str) -> u32 {
        self.pane_value(pane, "#{history_size}")
            .parse()
            .expect("tmux reports a number")
    }

    fn reset(&self, pane: &str) {
        let environment = MapEnvironment::new()
            .with("TMUX", self.socket.to_string_lossy().as_ref())
            .with("TMUX_PANE", pane);
        block_on(clear_tmux_screen_and_history(
            &CapturingTerminalOutput::new(),
            &OnSocket {
                socket: &self.socket,
                spawn: NativeProcessSpawn::new(),
            },
            &BlockingTimer,
            &environment,
            &Tracer::disabled(),
        ));
    }
}

impl Drop for IsolatedTmux {
    fn drop(&mut self) {
        let _ = StdCommand::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .arg("kill-server")
            .output();
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Sends every `tmux` the reset runs to the isolated server.
struct OnSocket<'a> {
    socket: &'a Path,
    spawn: NativeProcessSpawn,
}

#[async_trait::async_trait]
impl ProcessSpawn for OnSocket<'_> {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        let mut routed = Command::new(command.program.clone())
            .arg("-S")
            .arg(self.socket.to_string_lossy().into_owned());
        for arg in command.args {
            routed = routed.arg(arg);
        }
        self.spawn.run(routed).await
    }
}

#[test]
fn a_reset_leaves_a_pane_in_copy_mode_and_its_history_alone() {
    let Some(tmux) = IsolatedTmux::start("mode") else {
        return;
    };
    let pane = tmux.pane();
    tmux.fill_history(&pane);
    tmux.tmux(&["copy-mode", "-t", &pane]);
    let history = tmux.history_size(&pane);

    tmux.reset(&pane);

    assert_eq!(tmux.pane_value(&pane, "#{pane_in_mode}"), "1");
    assert_eq!(tmux.history_size(&pane), history);
}

#[test]
fn a_reset_clears_the_history_of_a_pane_in_no_mode() {
    let Some(tmux) = IsolatedTmux::start("plain") else {
        return;
    };
    let pane = tmux.pane();
    tmux.fill_history(&pane);

    tmux.reset(&pane);

    assert_eq!(tmux.pane_value(&pane, "#{pane_in_mode}"), "0");
    assert_eq!(tmux.history_size(&pane), 0);
}
