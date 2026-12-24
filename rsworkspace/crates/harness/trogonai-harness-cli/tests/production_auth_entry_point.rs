//! Authentication and provider selection through a production entry point.
//!
//! This file is the authentication slice of production entry-point coverage:
//! every test spawns the actual compiled `trogonai-agent` binary (`env!("CARGO_BIN_EXE_trogonai-agent")`)
//! as a real child
//! OS process and drives it from outside, the same standard used by
//! `release_binary_pty.rs` for the release-binary PTY tests -- nothing here
//! calls trogonai's library code in-process.
//!
//! The authentication paths are deterministic and network-free, so no PTY
//! and no controlling terminal are needed:
//!
//! - `TROGONAI_AGENT_AUTH_MODE=host-managed` makes the trogonai `trogonai-harness-auth` crate's
//!   `AuthMode::parse` select [`trogonai_harness_auth::AuthMode::HostManaged`], which
//!   `crates/harness/trogonai-harness-cli/src/entry/provider_auth.rs`'s `run_login`,
//!   `run_logout` and `run_teams` each check first and short-circuit on:
//!   no OAuth machinery, no network, just
//!   `crates/harness/trogonai-harness-cli/src/surface/provider_activation.rs`'s
//!   `write_host_managed_auth_result` writing
//!   `trogonai_harness_auth::HOST_MANAGED_AUTH_MESSAGE` to standard output and returning
//!   `RunResult::HandledSuccess`, which `entry/mod.rs` maps to
//!   `BeforeInteractiveResult::Returned`, mapped in turn to process exit
//!   code 0 (`entry/mod.rs`: `BeforeInteractiveResult::Returned => 0`, and
//!   `main.rs`: `ExitCode::from(trogonai_harness_cli::entry::main(&raw_args))`).
//! - An unrecognized (or multi-word) provider argument to `trogonai-agent login` fails
//!   argument parsing itself, in `crates/harness/trogonai-harness-cli/src/surface/support.rs`'s
//!   `parse_login_provider`, before any auth-mode check runs at all: this
//!   path is `RunResult::HandledFailure`, mapped to exit code 1, and prints
//!   the same usage line regardless of which auth mode is active.
//!
//! Every test below sets its own disposable `$HOME`: `trogonai`'s entry point
//! opens `$HOME` unconditionally before dispatching any command (including
//! these), so a missing or shared `$HOME` would either fail every test the
//! same way for an unrelated reason, or make two tests interfere with a
//! real developer's `~/.trogonai-agent`. `TempHome` is a hand-rolled equivalent of
//! `release_binary_pty.rs`'s own `TempHome`: no `tempfile` crate exists in
//! this workspace.
#![allow(clippy::expect_used, clippy::panic)]

use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/private_modes.rs"]
mod private_modes;

/// How long a host-managed short-circuit or an argument-parse failure is
/// given to exit before the test kills it and fails loudly. Both paths do
/// no network and no OAuth, so a real pass finishes in well under a second;
/// this only bounds an unexpected hang (for example, an auth mode that was
/// not actually recognized as host-managed, falling through into real OAuth
/// machinery that waits on a browser or on stdin).
const CHILD_TIMEOUT: Duration = Duration::from_secs(10);

static TEMP_HOME_ORDINAL: AtomicU64 = AtomicU64::new(0);

/// A disposable `$HOME`, removed when dropped. See the module doc for why
/// every test needs one of its own.
struct TempHome {
    path: PathBuf,
}

impl TempHome {
    fn create(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the system clock is after 1970")
            .as_nanos();
        let ordinal = TEMP_HOME_ORDINAL.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("trogonai-auth-entry-{label}-{stamp}-{ordinal}"));
        std::fs::create_dir_all(&path).expect("a fresh temp directory can always be created");
        let path = path.canonicalize().expect("the scratch home was just created");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// What a bounded run of the real `trogonai-agent` binary produced.
struct Finished {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// Runs the real `trogonai-agent` binary with `args` and `home` as `$HOME`, plus
/// whichever extra `env` pairs the caller supplies, and collects its exit
/// status and output. Standard input is closed rather than inherited, so a
/// binary that unexpectedly falls through to an interactive prompt fails
/// fast on a read of a closed pipe instead of blocking on a real terminal.
///
/// Bounded by [`CHILD_TIMEOUT`]: on timeout this kills the child and panics
/// with what was captured so far, rather than hanging the suite. Output is
/// read only after the child has exited, which is safe here because the
/// authentication responses and command help fit within a pipe's kernel
/// buffer, so there is no producer/consumer deadlock
/// to guard against the way `release_binary_pty.rs`'s PTY tests must.
fn run_trogonai(args: &[&str], home: &Path, env: &[(&str, &str)]) -> Finished {
    let mut command = Command::new(agent_binary::path());
    command.args(args);
    command.env("HOME", home);
    for (key, value) in env {
        command.env(key, value);
    }
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());

    let mut child = command
        .spawn()
        .expect("the release trogonai binary this test crate built can always be spawned");

    let deadline = Instant::now() + CHILD_TIMEOUT;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .expect("polling a spawned child's status does not itself fail")
        {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "trogonai-agent {args:?} did not exit within {CHILD_TIMEOUT:?}; it is not on either of the \
                 network-free paths this test exercises, so something fell through to real OAuth \
                 machinery or an interactive prompt"
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let mut stdout = String::new();
    child
        .stdout
        .take()
        .expect("standard output was requested piped above")
        .read_to_string(&mut stdout)
        .expect("a short, already-written line of standard output is valid UTF-8");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .expect("standard error was requested piped above")
        .read_to_string(&mut stderr)
        .expect("a short, already-written line of standard error is valid UTF-8");

    Finished { status, stdout, stderr }
}

/// `trogonai-agent login codex` under `TROGONAI_AGENT_AUTH_MODE=host-managed` never reaches OAuth:
/// it prints the host-managed message and exits 0.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn trogonai_login_under_host_managed_auth_mode_prints_the_host_managed_message_and_exits_zero() {
    let home = TempHome::create("login-host-managed");
    let finished = run_trogonai(
        &["login", "codex"],
        home.path(),
        &[("TROGONAI_AGENT_AUTH_MODE", "host-managed")],
    );

    assert_eq!(
        finished.stdout, "Authentication is managed by the host.\n",
        "stderr was: {:?}",
        finished.stderr
    );
    assert_eq!(finished.stderr, "");
    assert_eq!(finished.status.code(), Some(0));
}

/// `trogonai-agent logout codex` under `TROGONAI_AGENT_AUTH_MODE=host-managed` takes the same
/// short-circuit as login, at its own separate check site in
/// `provider_auth.rs`.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn trogonai_logout_under_host_managed_auth_mode_prints_the_host_managed_message_and_exits_zero() {
    let home = TempHome::create("logout-host-managed");
    let finished = run_trogonai(
        &["logout", "codex"],
        home.path(),
        &[("TROGONAI_AGENT_AUTH_MODE", "host-managed")],
    );

    assert_eq!(
        finished.stdout, "Authentication is managed by the host.\n",
        "stderr was: {:?}",
        finished.stderr
    );
    assert_eq!(finished.stderr, "");
    assert_eq!(finished.status.code(), Some(0));
}

/// `trogonai-agent teams` under `TROGONAI_AGENT_AUTH_MODE=host-managed` takes the third, separate
/// short-circuit check site in `provider_auth.rs`'s `run_teams`.
///
/// `trogonai-agent provider` was tried here first and dropped: `run_provider` has no
/// host-managed short-circuit of its own at all. It always calls
/// `activate_provider_selection_fallible`, which treats `AuthMode::HostManaged`
/// as "skip `prepare_credential`" and otherwise still runs real settings and
/// catalog work -- a materially different, non-deterministic path, confirmed
/// by running it: it did not exit within this file's 10s watchdog. `run_teams`
/// is the real third site with the same message-and-return shape as
/// `run_login`/`run_logout`.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn trogonai_teams_under_host_managed_auth_mode_prints_the_host_managed_message_and_exits_zero() {
    let home = TempHome::create("teams-host-managed");
    let finished = run_trogonai(&["teams"], home.path(), &[("TROGONAI_AGENT_AUTH_MODE", "host-managed")]);

    assert_eq!(
        finished.stdout, "Authentication is managed by the host.\n",
        "stderr was: {:?}",
        finished.stderr
    );
    assert_eq!(finished.stderr, "");
    assert_eq!(finished.status.code(), Some(0));
}

/// An unrecognized provider argument to `trogonai-agent login` fails argument parsing
/// itself (`support.rs`'s `parse_login_provider`), in the default (local)
/// auth mode: real CLI dispatch, not a unit-level call into
/// `parse_login_provider` directly. This test alone does not show *when*
/// the parse failure happens relative to any auth-mode check -- local mode
/// is not a short-circuit, so the ordering is not observable here; the
/// sibling test below is the one that proves the ordering.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn trogonai_login_with_an_unrecognized_provider_prints_usage_and_exits_one() {
    let home = TempHome::create("login-bad-provider");
    let finished = run_trogonai(&["login", "not-a-real-provider"], home.path(), &[]);

    assert_eq!(finished.stdout, "");
    assert_eq!(finished.stderr, "usage: trogonai-agent login [vercel|codex|grok]\n");
    assert_eq!(finished.status.code(), Some(1));
}

/// The genuine ordering proof: this sets `TROGONAI_AGENT_AUTH_MODE=host-managed`
/// *and* supplies a provider argument that fails `parse_login_provider`.
/// `dispatch_login` (`surface/run.rs`) calls `parse_login_provider` before
/// it ever calls `(deps.run_login)`, and the host-managed short-circuit
/// lives inside `run_login` (`entry/provider_auth.rs`), so the two checks
/// are in different functions with parsing always first, not a runtime
/// branch that happens to run this order. Were that reversed -- the
/// host-managed check reached before parsing -- this exact input would
/// print `HOST_MANAGED_AUTH_MESSAGE` instead, since host-managed mode is a
/// real, different branch this same input would hit first. Asserting the
/// usage line here, not the host-managed message, is therefore a real
/// discriminator between the two orderings, not a vacuous assertion that
/// would pass either way.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn trogonai_login_with_multiple_words_prints_usage_and_exits_one_even_under_host_managed_mode() {
    let home = TempHome::create("login-too-many-words");
    let finished = run_trogonai(
        &["login", "codex", "extra"],
        home.path(),
        &[("TROGONAI_AGENT_AUTH_MODE", "host-managed")],
    );

    assert_eq!(finished.stdout, "");
    assert_eq!(finished.stderr, "usage: trogonai-agent login [vercel|codex|grok]\n");
    assert_eq!(finished.status.code(), Some(1));
}

/// Writes the profile's settings owner-only, as the CLI keeps them.
///
/// The CLI refuses settings that anyone else can write, so leaving the mode to
/// the umask would make this test pass under 022 and fail under 002.
fn write_settings(path: &Path, contents: &str) {
    std::fs::write(path, contents).expect("settings written");
    #[cfg(unix)]
    {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("settings made owner-only");
    }
}

#[test]
fn trogonai_provider_on_the_selected_provider_still_asks_for_a_model_when_none_is_saved() {
    let home = TempHome::create("provider-selected-without-model");
    private_modes::create_private_dir_all(home.path().join(".trogonai-agent")).expect("a profile directory");
    let settings = home.path().join(".trogonai-agent/settings.json");

    write_settings(&settings, r#"{"provider":"codex","models":{"codex":"gpt-saved"}}"#);
    let saved = run_trogonai(
        &["provider", "codex"],
        home.path(),
        &[("TROGONAI_AGENT_AUTH_MODE", "host-managed")],
    );
    assert_eq!(saved.stdout, "Codex is already selected.\n", "{}", saved.stderr);
    assert_eq!(saved.status.code(), Some(0), "{}", saved.stderr);

    write_settings(&settings, r#"{"provider":"codex"}"#);
    let unsaved = run_trogonai(
        &["provider", "codex"],
        home.path(),
        &[
            ("TROGONAI_AGENT_AUTH_MODE", "host-managed"),
            ("TROGONAI_AGENT_MODEL", "gpt-env"),
        ],
    );
    assert!(
        !unsaved.stdout.contains("already selected"),
        "TROGONAI_AGENT_MODEL lasts one run, so it is no saved model: {} {}",
        unsaved.stdout,
        unsaved.stderr
    );
    assert!(
        unsaved.stderr.contains("model catalog"),
        "the command went on to choose a model: {}",
        unsaved.stderr
    );
}

#[test]
fn trogonai_help_makes_provider_selection_discoverable() {
    let home = TempHome::create("provider-overview-help");
    let finished = run_trogonai(&["--help"], home.path(), &[]);

    assert_eq!(finished.status.code(), Some(0), "{}", finished.stderr);
    assert!(finished.stdout.contains("provider <name>"));
    assert_eq!(finished.stderr, "");
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn trogonai_provider_help_explains_selection_and_the_command_still_dispatches() {
    let home = TempHome::create("provider-command-help");
    let help = run_trogonai(&["provider", "--help"], home.path(), &[]);

    assert_eq!(help.status.code(), Some(0), "{}", help.stderr);
    assert!(help.stdout.contains("trogonai-agent provider <name>"));
    assert!(help.stdout.contains("gateway"));
    assert!(help.stdout.contains("codex"));
    assert!(help.stdout.contains("grok"));
    assert_eq!(help.stderr, "");

    let selected = run_trogonai(
        &["provider", "gateway"],
        home.path(),
        &[("TROGONAI_AGENT_AUTH_MODE", "host-managed")],
    );
    assert_eq!(selected.status.code(), Some(0), "{}", selected.stderr);
    assert_eq!(selected.stdout, "Gateway is already selected.\n");
    assert_eq!(selected.stderr, "");
}
