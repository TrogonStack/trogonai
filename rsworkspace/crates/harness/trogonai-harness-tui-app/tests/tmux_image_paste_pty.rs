//! An image path pasted into the composer attaches the picture, and the
//! submitted turn tells a vision model where the saved copy lives. Skips when
//! tmux is not installed.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "support/tui_binary.rs"]
mod tui_binary;

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use serde_json::{Value, json};
use terminal_acceptance::{Profile, Provider, Reply};
use terminal_acceptance_tests as terminal_acceptance;

const WAIT: Duration = Duration::from_secs(15);
static SOCKET_ORDINAL: AtomicU64 = AtomicU64::new(0);

const PNG: [u8; 70] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49,
    0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d,
    0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

struct Tmux {
    output: PathBuf,
    socket: PathBuf,
    pane: String,
}

impl Tmux {
    fn start(home: &std::path::Path) -> Option<Self> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the clock is after 1970")
            .as_nanos();
        Self::start_at(home, stamp)
    }

    fn start_at(home: &std::path::Path, stamp: u128) -> Option<Self> {
        if Command::new("tmux").arg("-V").output().is_err() {
            eprintln!("SKIPPED: tmux is not installed");
            return None;
        }
        let socket = PathBuf::from(format!(
            "/tmp/trogonai-tmux-image-paste-{}-{stamp}-{}",
            std::process::id(),
            SOCKET_ORDINAL.fetch_add(1, Ordering::Relaxed)
        ));
        let config = home.join("tmux.conf");
        std::fs::write(&config, "set -g remain-on-exit on\nset -g status off\n")
            .expect("the isolated tmux configuration is writable");
        let output = home.join("tmux-output.bin");
        std::fs::write(&output, []).expect("the raw terminal output is writable");
        let mut tmux = Self {
            output,
            socket,
            pane: String::new(),
        };
        tmux.pane = tmux.run(&[
            "-f",
            &config.to_string_lossy(),
            "new-session",
            "-P",
            "-F",
            "#{pane_id}",
            "-d",
            "-x",
            "120",
            "-y",
            "40",
            "-c",
            &home.join("workspace").to_string_lossy(),
            "-e",
            &format!("HOME={}", home.display()),
            "-e",
            "TROGONAI_AGENT_AUTO_UPGRADE=0",
            "-e",
            "TROGONAI_AGENT_DISABLE_KEYCHAIN=1",
            "-e",
            "TERM=xterm-256color",
            "-e",
            &format!("TROGONAI_AGENT_FIXTURE_BINARY={}", tui_binary::path()),
            "read -r ready; exec \"$TROGONAI_AGENT_FIXTURE_BINARY\" tui",
        ]);
        tmux.run(&[
            "pipe-pane",
            "-t",
            &tmux.pane,
            &format!("cat > '{}'", tmux.output.to_string_lossy().replace('\'', "'\\''")),
        ]);
        std::fs::write(
            home.join("tmux-identity.internal.trogonai.md"),
            format!(
                "socket={}\nserver_pid={}\npane={}\nworkspace={}\n",
                tmux.socket.display(),
                tmux.run(&["display-message", "-p", "#{pid}"]),
                tmux.pane,
                tmux.run(&["display-message", "-p", "-t", &tmux.pane, "#{pane_current_path}"])
            ),
        )
        .expect("the fixture's tmux identity is retained");
        tmux.run(&["send-keys", "-t", &tmux.pane, "Enter"]);
        tmux.wait_for("the composer", |screen| screen.contains('┃'));
        Some(tmux)
    }

    fn run(&self, args: &[&str]) -> String {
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

    fn screen(&self) -> String {
        self.run(&["capture-pane", "-p", "-J", "-t", &self.pane])
    }

    fn wait_for(&self, what: &str, done: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(&self.screen()) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; screen:\n{}",
                self.screen()
            );
            sleep(Duration::from_millis(20));
        }
    }

    fn bracketed_paste(&self) -> Option<bool> {
        std::fs::read(&self.output)
            .expect("the terminal output is readable")
            .windows(b"\x1b[?2004h".len())
            .rev()
            .find_map(|sequence| match sequence {
                b"\x1b[?2004h" => Some(true),
                b"\x1b[?2004l" => Some(false),
                _ => None,
            })
    }

    fn pane_dead(&self) -> bool {
        self.run(&["display-message", "-p", "-t", &self.pane, "#{pane_dead}"]) == "1"
    }

    fn wait_until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; screen:\n{}",
                self.screen()
            );
            sleep(Duration::from_millis(20));
        }
    }

    fn paste(&self, text: &str) {
        self.run(&["set-buffer", "-b", "image-path", text]);
        self.run(&["paste-buffer", "-p", "-b", "image-path", "-t", &self.pane]);
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .arg("kill-server")
            .output();
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_pasted_image_path_reaches_a_vision_model_with_its_saved_copy_note() {
    let provider = Provider::new(vec![Reply::Text("TROGONAI_IMAGE_PASTE_SEEN")]);
    let profile = Profile::new("image-paste", Some(provider.url()), false);
    provider.retain_requests(&profile);

    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&settings_path).expect("settings are readable"))
        .expect("settings are JSON");
    settings["providers"]["pty"]["model_metadata"] =
        json!({"pty/model":{"supports_vision":true,"supports_tool_use":true}});
    std::fs::write(&settings_path, settings.to_string()).expect("settings are writable");

    let shots = profile.home().join("workspace/shots");
    std::fs::create_dir_all(&shots).expect("a scratch folder is writable");
    let original = shots.join("pasted.png");
    std::fs::write(&original, PNG).expect("the image is writable");

    let Some(tmux) = Tmux::start(profile.home()) else {
        return;
    };
    tmux.paste(&original.to_string_lossy());
    tmux.wait_for("the image badge in the composer", |screen| {
        screen.contains("[Image #1]")
    });
    tmux.run(&["send-keys", "-t", &tmux.pane, "-l", " describe it"]);
    tmux.run(&["send-keys", "-t", &tmux.pane, "Enter"]);
    tmux.wait_for("the reply", |screen| screen.contains("TROGONAI_IMAGE_PASTE_SEEN"));

    let request = provider.request(0).to_string();
    assert!(request.contains("image_url"), "the picture is sent natively: {request}");
    assert!(
        request.contains("[Image #1 (image/png) is saved at "),
        "the saved copy note is missing: {request}"
    );
    assert!(
        !request.contains(&*original.to_string_lossy()),
        "the request names the session copy, not the pasted path: {request}"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn bracketed_paste_is_on_while_the_composer_runs_and_off_after_each_way_out() {
    for way_out in ["typing /exit", "SIGTERM", "SIGHUP"] {
        let profile = Profile::new("bracketed-paste", None, false);
        let Some(tmux) = Tmux::start(profile.home()) else {
            return;
        };
        tmux.wait_until(&format!("the composer to enable bracketed paste ({way_out})"), |tmux| {
            tmux.bracketed_paste() == Some(true)
        });

        match way_out {
            "typing /exit" => {
                tmux.run(&["send-keys", "-t", &tmux.pane, "-l", "/exit"]);
                tmux.run(&["send-keys", "-t", &tmux.pane, "Enter"]);
            }
            signal => {
                let pid = tmux.run(&["display-message", "-p", "-t", &tmux.pane, "#{pane_pid}"]);
                let name = signal.trim_start_matches("SIG");
                let status = Command::new("kill")
                    .args([&format!("-{name}"), &pid])
                    .status()
                    .expect("kill runs");
                assert!(status.success());
            }
        }

        tmux.wait_until("trogonai-agent to leave", Tmux::pane_dead);
        tmux.wait_until(&format!("bracketed paste to be disabled after {way_out}"), |tmux| {
            tmux.bracketed_paste() == Some(false)
        });
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn simultaneous_fixture_timestamps_keep_actual_tmux_servers_isolated() {
    let first_profile = Profile::new("tmux-same-clock-first", None, false);
    let second_profile = Profile::new("tmux-same-clock-second", None, false);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_nanos();
    let Some(first) = Tmux::start_at(first_profile.home(), stamp) else {
        return;
    };
    let Some(second) = Tmux::start_at(second_profile.home(), stamp) else {
        return;
    };
    assert_ne!(
        first.run(&["display-message", "-p", "#{pid}"]),
        second.run(&["display-message", "-p", "#{pid}"]),
        "separate fixtures must own separate actual tmux servers even at the same clock reading"
    );
    for (fixture, profile) in [(&first, &first_profile), (&second, &second_profile)] {
        assert_eq!(
            fixture.run(&["display-message", "-p", "-t", &fixture.pane, "#{pane_current_path}"]),
            profile.workspace().to_string_lossy(),
            "the captured pane belongs to its fixture profile"
        );
    }
}
