//! Real-binary PTY coverage for the `@` file picker in the composer: it paints
//! up to ten rows when the terminal leaves room, Up and Down scroll the rows
//! actually painted, and accepting inserts the chosen path. Skips when tmux is
//! not installed, mirroring `fresh_session_scrollback_pty.rs`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "support/tui_binary.rs"]
mod tui_binary;

use std::path::PathBuf;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const WAIT: Duration = Duration::from_secs(20);
const FILE_COUNT: usize = 14;

struct TmuxTrogonai {
    socket: PathBuf,
    home: PathBuf,
    pane: String,
    rows: u16,
    no_color_nonempty: bool,
}

struct PickerFrame {
    paths: Vec<String>,
    styles: Vec<(String, trogonai_harness_terminal::engine::Style)>,
    diagnostic: String,
}

impl PickerFrame {
    fn style(&self, path: &str) -> Option<trogonai_harness_terminal::engine::Style> {
        self.styles
            .iter()
            .find(|(name, _)| name == path)
            .map(|(_, style)| *style)
    }
}

impl TmuxTrogonai {
    fn start(label: &str, rows: u16, no_color: &str) -> Option<Self> {
        if Command::new("tmux").arg("-V").output().is_err() {
            eprintln!("SKIPPED: tmux is not installed");
            return None;
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the clock is after 1970")
            .as_nanos();
        let unique = format!("{label}-{}-{stamp}", std::process::id());
        let home = scratch_home(&unique);
        let socket = PathBuf::from(format!("/tmp/trogonai-tmux-{unique}"));
        let config = home.join("tmux.conf");
        std::fs::write(&config, "set -g remain-on-exit on\nset -g status off\n")
            .expect("the isolated tmux configuration is writable");
        let workspace = home.join("workspace");
        let mut server = Self {
            socket,
            home: home.clone(),
            pane: String::new(),
            rows,
            no_color_nonempty: !no_color.is_empty(),
        };
        let home_env = format!("HOME={}", home.display());
        server.tmux(&[
            "-f",
            &config.to_string_lossy(),
            "new-session",
            "-d",
            "-x",
            "120",
            "-y",
            &rows.to_string(),
            "-c",
            &workspace.to_string_lossy(),
            "-e",
            &home_env,
            "-e",
            "TROGONAI_AGENT_AUTO_UPGRADE=0",
            "-e",
            "TROGONAI_AGENT_DISABLE_KEYCHAIN=1",
            "-e",
            &format!("NO_COLOR={no_color}"),
            "-e",
            "TERM=xterm-256color",
            &format!("{} tui", tui_binary::path()),
        ]);
        server.pane = server.tmux(&["display-message", "-p", "#{pane_id}"]);
        server.wait_for_screen("the composer", |screen| screen.contains('┃'));
        Some(server)
    }

    fn tmux(&self, args: &[&str]) -> String {
        self.tmux_raw(args).trim().to_owned()
    }

    fn tmux_raw(&self, args: &[&str]) -> String {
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
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn screen(&self) -> String {
        self.tmux(&["capture-pane", "-p", "-J", "-t", &self.pane])
    }

    fn wait_for_screen(&self, what: &str, mut done: impl FnMut(&str) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            let screen = self.screen();
            if done(&screen) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; screen:\n{screen}"
            );
            sleep(Duration::from_millis(25));
        }
    }

    fn type_literal(&self, text: &str) {
        self.tmux(&["send-keys", "-t", &self.pane, "-l", text]);
    }

    fn press(&self, key: &str) {
        self.tmux(&["send-keys", "-t", &self.pane, key]);
    }

    fn picker_frame(&self) -> PickerFrame {
        let raw_styled = self.tmux_raw(&["capture-pane", "-p", "-e", "-t", &self.pane]);
        let styled = raw_styled.trim();
        let mut grid = trogonai_harness_terminal::engine::Grid::new(120, self.rows).unwrap();
        for (row, line) in styled.lines().enumerate() {
            grid.feed(format!("\x1b[{};1H{line}", row + 1).as_bytes()).unwrap();
        }
        let mut paths = Vec::new();
        let mut styles = Vec::new();
        let mut samples = Vec::new();
        for row in 1..=self.rows {
            let line: String = (1..=120)
                .map(|column| grid.cell_at(row, column).unwrap().codepoint)
                .collect();
            if let Some(path) = picker_paths(&line).into_iter().next() {
                let column = u16::try_from(line.chars().position(|ch| !ch.is_whitespace()).unwrap()).unwrap() + 1;
                let path_column = u16::try_from(line.find(&path).unwrap()).unwrap() + 1;
                let cells = path
                    .chars()
                    .enumerate()
                    .map(|(offset, _)| {
                        let col = path_column + u16::try_from(offset).unwrap();
                        let cell = grid.cell_at(row, col).unwrap();
                        (col, cell.codepoint, cell.style)
                    })
                    .collect::<Vec<_>>();
                samples.push(format!(
                    "path={path:?} row={row} oracle_col={column} name_col={path_column} cells={cells:?}"
                ));
                styles.push((path.clone(), grid.cell_at(row, column).unwrap().style));
                paths.push(path);
            }
        }
        let binary = std::fs::metadata(tui_binary::path()).unwrap();
        let diagnostic = format!(
            "cols=120 expected_rows={} raw_lines={} child_NO_COLOR_present=true child_NO_COLOR_nonempty={} binary_len={} binary_modified={:?}\nsamples={samples:#?}\nraw_capture={raw_styled:?}",
            self.rows,
            raw_styled.lines().count(),
            self.no_color_nonempty,
            binary.len(),
            binary.modified().unwrap()
        );
        PickerFrame {
            paths,
            styles,
            diagnostic,
        }
    }

    fn wait_for_picker_frame(&self, what: &str, mut done: impl FnMut(&PickerFrame) -> bool) -> PickerFrame {
        let deadline = Instant::now() + WAIT;
        loop {
            let frame = self.picker_frame();
            if done(&frame) {
                return frame;
            }
            if Instant::now() >= deadline {
                let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .ancestors()
                    .nth(4)
                    .unwrap()
                    .to_path_buf();
                let directory = root.join(".trogonai/analysis");
                std::fs::create_dir_all(&directory).unwrap();
                let label = self.home.file_name().unwrap().to_string_lossy();
                let receipt = directory.join(format!("{label}.picker-style.internal.trogonai.md"));
                std::fs::write(
                    &receipt,
                    format!("what={what}\npaths={:?}\n{}\n", frame.paths, frame.diagnostic),
                )
                .unwrap();
                panic!(
                    "timed out waiting for {what}: {:?}; diagnostic={}; {}",
                    frame.paths,
                    receipt.display(),
                    frame.diagnostic
                );
            }
            sleep(Duration::from_millis(25));
        }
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

fn scratch_home(unique: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("trogonai-file-picker-home-{unique}"));
    std::fs::create_dir_all(home.join(".trogonai-agent")).expect("a scratch profile is writable");
    std::fs::write(
        home.join(".trogonai-agent/settings.json"),
        r#"{"context":false,"session_titles":false,"permission_mode":"ask","notifications":{"turn_end":false,"attention_required":false,"max":false}}"#,
    )
    .expect("scratch settings are writable");
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).expect("a scratch workspace is writable");
    for index in 0..FILE_COUNT {
        std::fs::write(workspace.join(format!("pick_{index:02}.txt")), "x\n").expect("a scratch file is writable");
    }
    home.canonicalize().expect("the scratch home exists")
}

fn picker_paths(screen: &str) -> Vec<String> {
    screen
        .lines()
        .filter(|line| !line.contains('┃'))
        .filter_map(|line| {
            let trimmed = line.trim();
            let name = trimmed.strip_prefix("pick_")?;
            let digits: String = name.chars().take_while(char::is_ascii_digit).collect();
            name[digits.len()..]
                .starts_with(".txt")
                .then(|| format!("pick_{digits}.txt"))
        })
        .collect()
}

fn composer_line(screen: &str) -> String {
    screen
        .lines()
        .find(|line| line.contains('┃'))
        .unwrap_or_default()
        .to_owned()
}

fn open_picker(trogonai: &TmuxTrogonai, expected_rows: usize) -> PickerFrame {
    trogonai.type_literal("@pick");
    trogonai.wait_for_picker_frame("the initial selected file", |frame| {
        frame.paths.len() == expected_rows
            && frame.style("pick_00.txt").is_some()
            && frame.style("pick_01.txt").is_some()
            && frame.style("pick_00.txt") != frame.style("pick_01.txt")
    })
}

fn press_times(trogonai: &TmuxTrogonai, key: &str, times: usize) {
    for _ in 0..times {
        trogonai.press(key);
    }
}

/// Acceptance criteria 1 to 3 (tall terminal): the picker paints ten rows,
/// moving past the tenth row scrolls the painted window, and accepting
/// inserts the highlighted path.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn at_picker_paints_ten_rows_scrolls_and_inserts_the_chosen_path() {
    for no_color in ["", "1"] {
        let Some(trogonai) = TmuxTrogonai::start("tall", 40, no_color) else {
            return;
        };

        let initial = open_picker(&trogonai, 10);
        assert_eq!(initial.paths.len(), 10, "ten rows on a 40 row terminal");
        let selected_style = initial.style("pick_00.txt").unwrap();

        press_times(&trogonai, "Down", 10);
        let scrolled = trogonai
            .wait_for_picker_frame("the tenth Down to be painted", |frame| {
                frame.style("pick_10.txt") == Some(selected_style)
            })
            .paths;
        assert_eq!(scrolled.len(), 10, "the window keeps ten rows");
        assert_eq!(
            scrolled[..9],
            initial.paths[1..],
            "the window scrolled by one row once the selection passed row ten"
        );
        let chosen = scrolled.last().expect("a last row").clone();

        trogonai.press("Tab");
        let expected = format!("@{chosen}");
        trogonai.wait_for_screen("the chosen path in the composer", |screen| {
            composer_line(screen).trim_end().ends_with(&expected) && picker_paths(screen).is_empty()
        });
    }
}

/// Acceptance criterion 3 (short terminal): at six rows, moving back up keeps
/// the window until the selection passes its top row.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn at_picker_on_a_short_terminal_keeps_its_window_when_moving_back_up() {
    for no_color in ["", "1"] {
        let Some(trogonai) = TmuxTrogonai::start("short", 16, no_color) else {
            return;
        };

        let initial = open_picker(&trogonai, 6);
        let selected_style = initial.style("pick_00.txt").unwrap();
        press_times(&trogonai, "Down", 8);
        let scrolled = trogonai
            .wait_for_picker_frame("all eight Down keys to be painted", |frame| {
                frame.style("pick_08.txt") == Some(selected_style)
            })
            .paths;
        assert_eq!(scrolled.len(), 6);

        trogonai.press("Up");
        let after_up = trogonai.wait_for_picker_frame("Up to select the preceding file", |frame| {
            frame.style("pick_07.txt") == Some(selected_style)
                && frame.style("pick_08.txt").is_some_and(|style| style != selected_style)
        });
        assert_eq!(
            after_up.paths, scrolled,
            "moving up inside the window must not scroll it"
        );
    }
}
