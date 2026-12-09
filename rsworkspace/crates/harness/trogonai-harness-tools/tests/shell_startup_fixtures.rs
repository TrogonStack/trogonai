#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Native shell startup behavior, against startup files in an isolated home.

#![cfg(all(unix, not(target_arch = "wasm32")))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures_executor::block_on;
use trogonai_harness_contracts::{CommandEnvironment, ShellProfile};
use trogonai_harness_host::Environment as _;
use trogonai_harness_host::trace::{CapturingTraceSink, Tracer};
use trogonai_harness_host_native::entropy::SystemEntropy;
use trogonai_harness_host_native::{NativeProcessSpawn, ProcessEnvironment, SystemClock};
use trogonai_harness_permissions::command_effect::{DirectReadOnlyPlan, DirectStage, EnvironmentProfile, TargetOs};
use trogonai_harness_permissions::shell_invocation::shell_word;
use trogonai_harness_tooling::command_contract::RunCommandResult;
use trogonai_harness_tooling::command_execution::{CommandRun, Machine, execute_command};
use trogonai_harness_tooling::direct_execution::{DirectRun, Unwatched, execute_direct_read_only};
use trogonai_harness_tooling::shell_snapshot::{
    MAX_NOTICE_BYTES, ShellCapture, ShellSnapshots, StartupApproval, StartupDirectories, startup_approval,
};
use trogonai_harness_tools::shell::NativeStartupFileStamps;

const BASH_CANDIDATES: &[&str] = &[
    "/opt/homebrew/bin/bash",
    "/usr/local/bin/bash",
    "/bin/bash",
    "/usr/bin/bash",
];
const ZSH_CANDIDATES: &[&str] = &[
    "/opt/homebrew/bin/zsh",
    "/usr/local/bin/zsh",
    "/bin/zsh",
    "/usr/bin/zsh",
];

const STARTUP_DEFINITIONS: &str = r#"alias trogonaialias='echo alias-ran'
trogonaifunc() { echo "func-ran:$1"; }
export PATH="$HOME/bin:$PATH"
export TROGONAI_FIXTURE_EXPORT=exported
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bash,
    Zsh,
}

impl Kind {
    const fn name(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
        }
    }

    fn real_shell(self) -> Option<PathBuf> {
        let candidates = match self {
            Self::Bash => BASH_CANDIDATES,
            Self::Zsh => ZSH_CANDIDATES,
        };
        candidates.iter().map(PathBuf::from).find(|path| path.is_file())
    }
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    wrapper: PathBuf,
}

impl Fixture {
    fn new(kind: Kind, extra_startup: &str) -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let real = kind.real_shell()?;
        let root = std::env::temp_dir().join(format!(
            "trogonai-shell-fixture-{}-{}-{}",
            kind.name(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let home = root.join("home");
        let shells = root.join("shells");
        let bin = home.join("bin");
        let work = root.join("work");
        for dir in [&home, &shells, &bin, &work] {
            fs::create_dir_all(dir).expect("fixture directory");
        }
        write_executable(&bin.join("trogonaibin"), "#!/bin/sh\necho bin-ran\n");

        let startup = format!("{STARTUP_DEFINITIONS}{extra_startup}");
        let home_word = shell_word(home.to_str().unwrap());
        let real_word = shell_word(real.to_str().unwrap());
        match kind {
            Kind::Bash => {
                fs::write(
                    home.join(".bash_profile"),
                    format!(
                        "unset BASH_ENV\nshopt -q login_shell || return 0\nexport HOME={home_word}\n. \"$HOME/.bashrc\"\n"
                    ),
                )
                .expect("bash_profile");
                fs::write(home.join(".bashrc"), startup).expect("bashrc");
            }
            Kind::Zsh => {
                fs::write(home.join(".zshrc"), format!("export HOME={home_word}\n{startup}")).expect("zshrc");
            }
        }

        let shell_setup = match kind {
            Kind::Bash => format!(
                "export BASH_ENV={}\n",
                shell_word(home.join(".bash_profile").to_str().unwrap())
            ),
            Kind::Zsh => format!(
                "if [ \"$1\" = -f ] && [ \"$2\" = -c ]; then\n  shift 2\n  fixture_command=$1\n  shift\n  fixture_home_setup={}\n  exec {real_word} -d -f -c \"$fixture_home_setup$fixture_command\" \"$@\"\nfi\nset -- -d \"$@\"\n",
                shell_word(&format!("export HOME={home_word}\n")),
            ),
        };
        let wrapper = shells.join(kind.name());
        write_executable(
            &wrapper,
            &format!(
                "#!/bin/sh\nunset BASH_ENV ENV ZDOTDIR\nexport HOME={home_word}\nexport ZDOTDIR={home_word}\n[ -n \"$TROGONAI_FIXTURE_SEEDED\" ] || export PATH=/usr/bin:/bin:/usr/sbin:/sbin\nexport TROGONAI_FIXTURE_SEEDED=1\n{shell_setup}exec {real_word} \"$@\"\n",
            ),
        );
        Some(Self { root, home, wrapper })
    }

    fn work(&self) -> String {
        self.root.join("work").display().to_string()
    }

    fn environment(&self, profile: ShellProfile) -> CommandEnvironment {
        CommandEnvironment::shell(profile, self.wrapper.clone())
    }

    fn run(&self, profile: ShellProfile, command: &str) -> RunCommandResult {
        self.run_from(None, profile, command, StartupApproval::Unbound)
    }

    fn replay(&self, owner: &ShellSnapshots, command: &str) -> RunCommandResult {
        self.run_from(Some(owner), ShellProfile::User, command, StartupApproval::Unbound)
    }

    fn run_from(
        &self,
        owner: Option<&ShellSnapshots>,
        profile: ShellProfile,
        command: &str,
        startup: StartupApproval,
    ) -> RunCommandResult {
        self.traced(owner, profile, command, startup, &Tracer::disabled())
    }

    fn traced(
        &self,
        owner: Option<&ShellSnapshots>,
        profile: ShellProfile,
        command: &str,
        startup: StartupApproval,
        tracer: &Tracer,
    ) -> RunCommandResult {
        let environment = self.environment(profile);
        let cwd = self.work();
        let spawn = NativeProcessSpawn::new();
        let clock = SystemClock::new();
        let machine = Machine {
            spawn: &spawn,
            clock: &clock,
            snapshots: owner,
        };
        block_on(execute_command(
            &CommandRun::of(command, &cwd, &environment, target()).approved_for(startup),
            &machine,
            tracer,
            &mut Unwatched,
        ))
        .expect("the command produced a result")
    }

    fn owner(&self) -> ShellSnapshots {
        self.owner_with(ShellCapture::new(
            Arc::new(NativeProcessSpawn::new()),
            entropy(),
            Arc::new(SystemClock::new()),
            target(),
        ))
    }

    fn owner_with(&self, capture: ShellCapture) -> ShellSnapshots {
        ShellSnapshots::new(
            Arc::new(capture),
            Arc::new(NativeStartupFileStamps),
            entropy(),
            StartupDirectories::new(Some(self.home.clone()), Some(self.home.clone())),
        )
    }

    fn startup_file(&self, kind: Kind) -> PathBuf {
        self.home.join(match kind {
            Kind::Bash => ".bashrc",
            Kind::Zsh => ".zshrc",
        })
    }

    fn append_startup(&self, kind: Kind, line: &str) {
        let path = self.startup_file(kind);
        let mut content = fs::read_to_string(&path).expect("startup file");
        content.push_str(line);
        fs::write(&path, content).expect("startup file");
    }

    fn startup_runs(&self) -> usize {
        fs::read_to_string(self.home.join("startup-runs"))
            .map(|runs| runs.lines().count())
            .unwrap_or(0)
    }
}

fn target() -> TargetOs {
    if cfg!(target_os = "macos") {
        TargetOs::MacOs
    } else {
        TargetOs::Linux
    }
}

fn entropy() -> Arc<SystemEntropy> {
    Arc::new(SystemEntropy::open().expect("entropy device"))
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).expect("executable fixture");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("executable bit");
}

fn exit_code(result: &RunCommandResult) -> Option<i64> {
    result.command_result.as_ref().and_then(|r| r.exit_code)
}

fn signal(result: &RunCommandResult) -> Option<u32> {
    result.command_result.as_ref().and_then(|r| r.signal)
}

fn each_shell(check: impl FnMut(Kind, &Fixture)) {
    each_shell_starting_with("", check);
}

fn each_shell_starting_with(extra_startup: &str, mut check: impl FnMut(Kind, &Fixture)) {
    for kind in [Kind::Bash, Kind::Zsh] {
        match Fixture::new(kind, extra_startup) {
            Some(fixture) => check(kind, &fixture),
            None => eprintln!("skipping {}: not installed", kind.name()),
        }
    }
}

#[test]
fn the_user_profile_sees_startup_aliases_functions_path_and_exports() {
    each_shell(|kind, fixture| {
        let result = fixture.run(
            ShellProfile::User,
            "trogonaialias; trogonaifunc arg; trogonaibin; echo \"export:$TROGONAI_FIXTURE_EXPORT\"",
        );
        for expected in ["alias-ran", "func-ran:arg", "bin-ran", "export:exported"] {
            assert!(
                result.output.contains(expected),
                "{}: {expected} missing from {}",
                kind.name(),
                result.output
            );
        }
        assert_eq!(exit_code(&result), Some(0), "{}", kind.name());
    });
}

#[test]
fn the_clean_profile_runs_none_of_the_startup_files() {
    each_shell(|kind, fixture| {
        let result = fixture.run(
            ShellProfile::Clean,
            "type trogonaialias >/dev/null 2>&1 || echo no-alias; type trogonaifunc >/dev/null 2>&1 || echo no-func; echo \"export:${TROGONAI_FIXTURE_EXPORT-unset}\"",
        );
        for expected in ["no-alias", "no-func", "export:unset"] {
            assert!(
                result.output.contains(expected),
                "{}: {expected} missing from {}",
                kind.name(),
                result.output
            );
        }
    });
}

#[test]
fn state_one_command_changes_never_reaches_the_next() {
    each_shell(|kind, fixture| {
        fixture.run(
            ShellProfile::User,
            "cd /; export TROGONAI_LEAK=leaked; alias trogonaileak='echo leaked-alias'; trogonaifunc() { echo redefined; }",
        );
        let result = fixture.run(
            ShellProfile::User,
            "pwd; echo \"leak:${TROGONAI_LEAK-unset}\"; type trogonaileak >/dev/null 2>&1 || echo no-leaked-alias; trogonaifunc again",
        );
        let output = &result.output;
        assert!(output.contains(&fixture.work()), "{}: {output}", kind.name());
        assert!(output.contains("leak:unset"), "{}: {output}", kind.name());
        assert!(output.contains("no-leaked-alias"), "{}: {output}", kind.name());
        assert!(output.contains("func-ran:again"), "{}: {output}", kind.name());
    });
}

#[test]
fn a_captured_command_has_no_terminal_on_its_standard_streams() {
    each_shell(|kind, fixture| {
        let result = fixture.run(
            ShellProfile::User,
            "[ -t 0 ] && echo stdin-tty || echo stdin-pipe; [ -t 1 ] && echo stdout-tty || echo stdout-pipe",
        );
        assert!(
            result.output.contains("stdin-pipe"),
            "{}: {}",
            kind.name(),
            result.output
        );
        assert!(
            result.output.contains("stdout-pipe"),
            "{}: {}",
            kind.name(),
            result.output
        );
    });
}

#[test]
fn exit_statuses_and_signals_reach_the_result_unchanged() {
    each_shell(|kind, fixture| {
        assert_eq!(
            exit_code(&fixture.run(ShellProfile::User, "exit 7")),
            Some(7),
            "{}",
            kind.name()
        );
        assert_eq!(
            exit_code(&fixture.run(ShellProfile::User, "exit 125")),
            Some(125),
            "{}",
            kind.name()
        );
        let killed = fixture.run(ShellProfile::User, "kill -TERM $$");
        assert_eq!(signal(&killed), Some(15), "{}: {killed:?}", kind.name());
        let interrupted = fixture.run(ShellProfile::User, "kill -INT $$");
        assert!(
            signal(&interrupted) == Some(2) || exit_code(&interrupted) == Some(130),
            "{}: {interrupted:?}",
            kind.name()
        );
    });
}

#[test]
fn the_fixture_never_touches_the_real_home() {
    each_shell(|kind, fixture| {
        let result = fixture.run(ShellProfile::User, "echo \"home:$HOME\"");
        assert!(
            result.output.contains(&format!("home:{}", fixture.home.display())),
            "{}: {}",
            kind.name(),
            result.output
        );
    });
}

const AGENT_PROBE: &str = "printf 'agent:[%s]\\n' \"$AI_AGENT\"";
const TROGONAI_AGENT_SEEN: &str = "agent:[trogonai-agent]";
const INHERITED_AGENT: &str = "other-agent";
const INHERITED_AGENT_MODE: &str = "TROGONAI_AGENT_TEST_INHERITED_AGENT";
const INHERITED_AGENT_TEST: &str = "every_command_trogonai_runs_sees_trogonai_as_the_agent";

fn direct_env(cwd: &str) -> RunCommandResult {
    let plan = DirectReadOnlyPlan {
        command: "env".to_owned(),
        cwd: cwd.to_owned(),
        stages: vec![DirectStage {
            executable: "/usr/bin/env",
            argv: vec!["/usr/bin/env".to_owned()],
            environment_profile: EnvironmentProfile::BasicReadOnly,
        }],
    };
    block_on(execute_direct_read_only(
        &DirectRun::of(&plan),
        &NativeProcessSpawn::new(),
        &SystemClock::new(),
        &mut Unwatched,
    ))
    .expect("the direct stage produced a result")
}

#[test]
fn every_command_trogonai_runs_sees_trogonai_as_the_agent() {
    let launched_with = ProcessEnvironment.var("AI_AGENT");
    if ProcessEnvironment.contains(INHERITED_AGENT_MODE) {
        assert_eq!(launched_with.as_deref(), Some(INHERITED_AGENT));
    }
    each_shell(|kind, fixture| {
        let owner = fixture.owner();
        for (route, result) in [
            ("clean", fixture.run(ShellProfile::Clean, AGENT_PROBE)),
            ("user", fixture.run(ShellProfile::User, AGENT_PROBE)),
            ("replay", fixture.replay(&owner, AGENT_PROBE)),
        ] {
            assert!(
                result.output.contains(TROGONAI_AGENT_SEEN),
                "{} {route}: {}",
                kind.name(),
                result.output
            );
        }
        assert!(owner.take_result_notice().is_none(), "{}", kind.name());
    });
    if Path::new("/usr/bin/env").is_file() {
        let direct = direct_env(&std::env::temp_dir().display().to_string());
        assert!(
            direct.output.lines().any(|line| line == "AI_AGENT=trogonai-agent"),
            "{}",
            direct.output
        );
    }
    assert_eq!(ProcessEnvironment.var("AI_AGENT"), launched_with);
}

#[test]
fn an_agent_that_launched_trogonai_is_not_the_agent_its_commands_see() {
    if ProcessEnvironment.contains(INHERITED_AGENT_MODE) {
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().expect("the test has an executable"))
        .args([INHERITED_AGENT_TEST, "--exact", "--nocapture"])
        .env(INHERITED_AGENT_MODE, "1")
        .env("AI_AGENT", INHERITED_AGENT)
        .stdin(Stdio::null())
        .output()
        .expect("the inherited-agent helper runs");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

const COUNTED_STARTUP: &str = "echo run >> \"$HOME/startup-runs\"\n";

#[test]
fn a_snapshot_replays_aliases_functions_path_and_exports_without_rerunning_startup() {
    each_shell_starting_with(COUNTED_STARTUP, |kind, fixture| {
        let owner = fixture.owner();
        for _ in 0..3 {
            let result = fixture.replay(
                &owner,
                "trogonaialias; trogonaifunc arg; trogonaibin; echo \"export:$TROGONAI_FIXTURE_EXPORT\"",
            );
            for expected in ["alias-ran", "func-ran:arg", "bin-ran", "export:exported"] {
                assert!(
                    result.output.contains(expected),
                    "{}: {expected} missing from {}",
                    kind.name(),
                    result.output
                );
            }
            assert_eq!(exit_code(&result), Some(0), "{}", kind.name());
        }
        assert_eq!(fixture.startup_runs(), 1, "{}", kind.name());
        assert!(owner.take_result_notice().is_none(), "{}", kind.name());
    });
}

#[test]
fn state_one_replayed_command_changes_never_reaches_the_next() {
    each_shell(|kind, fixture| {
        let owner = fixture.owner();
        fixture.replay(
            &owner,
            "cd /; export TROGONAI_LEAK=leaked; alias trogonaileak='echo leaked-alias'; trogonaifunc() { echo redefined; }",
        );
        let output = fixture
            .replay(
                &owner,
                "pwd; echo \"leak:${TROGONAI_LEAK-unset}\"; type trogonaileak >/dev/null 2>&1 || echo no-leaked-alias; trogonaifunc again",
            )
            .output;
        for expected in [
            fixture.work().as_str(),
            "leak:unset",
            "no-leaked-alias",
            "func-ran:again",
        ] {
            assert!(output.contains(expected), "{}: {output}", kind.name());
        }
    });
}

#[test]
fn a_replayed_command_keeps_its_exit_status_and_signals_and_runs_once() {
    each_shell(|kind, fixture| {
        let owner = fixture.owner();
        let counted = fixture.replay(&owner, "echo ran >> \"$HOME/command-runs\"; exit 125");
        assert_eq!(exit_code(&counted), Some(125), "{}", kind.name());
        let runs = fs::read_to_string(fixture.home.join("command-runs")).expect("runs");
        assert_eq!(runs.lines().count(), 1, "{}", kind.name());
        assert_eq!(exit_code(&fixture.replay(&owner, "exit 7")), Some(7), "{}", kind.name());
        let killed = fixture.replay(&owner, "kill -TERM $$");
        assert_eq!(signal(&killed), Some(15), "{}: {killed:?}", kind.name());
        let interrupted = fixture.replay(&owner, "kill -INT $$");
        assert!(
            signal(&interrupted) == Some(2) || exit_code(&interrupted) == Some(130),
            "{}: {interrupted:?}",
            kind.name()
        );
        assert!(owner.take_result_notice().is_none(), "{}", kind.name());
    });
}

#[test]
fn a_replayed_command_cannot_hide_its_own_output_behind_a_fake_start_marker() {
    each_shell(|kind, fixture| {
        let owner = fixture.owner();
        let result = fixture.replay(
            &owner,
            "printf 'before\\036trogonai-command-start:00000000000000000000000000000000\\036after\\n'",
        );
        for expected in ["before", "trogonai-command-start:0000", "after"] {
            assert!(
                result.output.contains(expected),
                "{}: {expected} missing from {}",
                kind.name(),
                result.output
            );
        }
    });
}

#[test]
fn startup_output_never_shows_up_as_a_replayed_command_s_output() {
    each_shell_starting_with(
        "echo READY-from-startup\necho READY-on-stderr >&2\n",
        |kind, fixture| {
            let owner = fixture.owner();
            let result = fixture.replay(&owner, "echo compiled");
            assert!(result.output.contains("compiled"), "{}", kind.name());
            assert!(!result.output.contains("READY"), "{}: {}", kind.name(), result.output);
        },
    );
}

#[test]
fn a_startup_secret_reaches_commands_but_no_trace_or_result() {
    const SECRET: &str = "trogonai-sentinel-4f1c2b";
    each_shell_starting_with(
        &format!("export TROGONAI_SENTINEL_TOKEN={SECRET}\n"),
        |kind, fixture| {
            let owner = fixture.owner();
            let sink = Arc::new(CapturingTraceSink::new());
            let tracer = Tracer::new(Arc::new(SystemClock::new())).with_sink(sink.clone());
            let result = fixture.traced(
                Some(&owner),
                ShellProfile::User,
                "[ -n \"$TROGONAI_SENTINEL_TOKEN\" ] && echo token-present",
                StartupApproval::Unbound,
                &tracer,
            );
            assert!(result.output.contains("token-present"), "{}", kind.name());
            assert!(!sink.written().is_empty(), "{}", kind.name());
            for place in [sink.written(), format!("{result:?}"), format!("{owner:?}")] {
                assert!(!place.contains(SECRET), "{}: {place}", kind.name());
            }
        },
    );
}

#[test]
fn a_real_capture_traces_its_steps_and_teardown_but_no_startup_secret() {
    const SECRET: &str = "trogonai-sentinel-9a7e3d";
    each_shell_starting_with(
        &format!("export TROGONAI_SENTINEL_TOKEN={SECRET}\necho {SECRET} >&2\n"),
        |kind, fixture| {
            let sink = Arc::new(CapturingTraceSink::new());
            let tracer = Tracer::new(Arc::new(SystemClock::new())).with_sink(sink.clone());
            let owner = fixture.owner_with(
                ShellCapture::new(
                    Arc::new(NativeProcessSpawn::new()),
                    entropy(),
                    Arc::new(SystemClock::new()),
                    target(),
                )
                .traced_by(Arc::new(tracer)),
            );
            let result = fixture.replay(&owner, "trogonaialias");
            assert!(result.output.contains("alias-ran"), "{}", kind.name());
            let written = sink.written();
            for step in [
                format!("shell snapshot capture started shell={}", kind.name()),
                "shell snapshot capture spawned".to_owned(),
                "shell snapshot capture first stdout bytes=".to_owned(),
                "shell snapshot capture first stderr bytes=".to_owned(),
                "shell snapshot capture read ended reason=complete".to_owned(),
                "shell snapshot capture stopping process group".to_owned(),
                "shell snapshot capture shell ".to_owned(),
                "shell snapshot capture payload parsed".to_owned(),
            ] {
                assert!(written.contains(&step), "{}: {step} in {written}", kind.name());
            }
            assert!(!written.contains(SECRET), "{}: {written}", kind.name());
        },
    );
}

#[test]
fn an_edit_to_the_startup_files_is_picked_up_and_voids_earlier_approvals() {
    each_shell_starting_with(COUNTED_STARTUP, |kind, fixture| {
        let owner = fixture.owner();
        fixture.replay(&owner, "true");
        let approved = startup_approval(Some(&owner));
        fixture.append_startup(kind, "alias trogonainew='echo new-alias'\n");

        let refused = fixture.run_from(
            Some(&owner),
            ShellProfile::User,
            "echo ran >> \"$HOME/command-runs\"",
            approved,
        );
        assert_eq!(exit_code(&refused), Some(126), "{}", kind.name());
        assert!(
            refused
                .output
                .contains("the shell startup files changed after it was approved"),
            "{}: {}",
            kind.name(),
            refused.output
        );
        assert!(!fixture.home.join("command-runs").exists(), "{}", kind.name());

        let reapproved = startup_approval(Some(&owner));
        let result = fixture.run_from(Some(&owner), ShellProfile::User, "trogonainew", reapproved);
        assert!(
            result.output.contains("new-alias"),
            "{}: {}",
            kind.name(),
            result.output
        );
        assert_eq!(fixture.startup_runs(), 2, "{}", kind.name());
    });
}

#[test]
fn a_capture_that_cannot_finish_falls_back_to_full_startup_with_one_notice() {
    each_shell_starting_with("sleep 2\n", |kind, fixture| {
        let owner = fixture.owner_with(
            ShellCapture::new(
                Arc::new(NativeProcessSpawn::new()),
                entropy(),
                Arc::new(SystemClock::new()),
                target(),
            )
            .limited_to(Duration::from_millis(200), 1024 * 1024),
        );
        let result = fixture.replay(&owner, "trogonaialias");
        assert!(
            result.output.contains("alias-ran"),
            "{}: {}",
            kind.name(),
            result.output
        );
        let notice = owner.take_result_notice().expect("a result notice");
        assert!(
            notice.as_str().starts_with("shell snapshot unavailable"),
            "{}: {notice}",
            kind.name()
        );
        assert!(notice.as_str().len() <= MAX_NOTICE_BYTES);
        assert!(owner.take_result_notice().is_none(), "{}", kind.name());
        assert!(owner.take_person_notice().is_some(), "{}", kind.name());
        assert!(owner.take_person_notice().is_none(), "{}", kind.name());
        fixture.replay(&owner, "true");
        assert!(owner.take_result_notice().is_none(), "{}", kind.name());
    });
}

#[test]
fn zsh_commands_keep_words_that_start_with_equals_literal_in_every_profile() {
    const COMMAND: &str = "echo before; echo ======; [ x == x ] && echo same; echo after";
    const EXPECTED: &str = "exit_code=0\n<stdout>\nbefore\n======\nsame\nafter\n</stdout>\n";
    let Some(fixture) = Fixture::new(Kind::Zsh, "setopt equals\n") else {
        eprintln!("skipping zsh: not installed");
        return;
    };

    let clean = fixture.run(ShellProfile::Clean, COMMAND);
    assert_eq!(clean.output, EXPECTED);
    let user = fixture.run(ShellProfile::User, COMMAND);
    assert_eq!(user.output, EXPECTED);
    let replayed = fixture.replay(&fixture.owner(), COMMAND);
    assert_eq!(replayed.output, EXPECTED);
}

#[test]
fn zsh_commands_keep_words_that_start_with_equals_literal_after_a_failed_capture() {
    let Some(fixture) = Fixture::new(Kind::Zsh, "setopt equals\nsleep 2\n") else {
        eprintln!("skipping zsh: not installed");
        return;
    };
    let owner = fixture.owner_with(
        ShellCapture::new(
            Arc::new(NativeProcessSpawn::new()),
            entropy(),
            Arc::new(SystemClock::new()),
            target(),
        )
        .limited_to(Duration::from_millis(200), 1024 * 1024),
    );

    let result = fixture.replay(&owner, "echo ======; [ x == x ] && echo same");
    assert_eq!(result.output, "exit_code=0\n<stdout>\n======\nsame\n</stdout>\n");
}

#[test]
#[ignore = "measurement, run explicitly"]
fn measure_repeated_command_startup() {
    const RUNS: usize = 20;
    const SLOW_STARTUP: &str = "sleep 0.1\n";
    for kind in [Kind::Bash, Kind::Zsh] {
        for (label, extra) in [("plain", ""), ("slow-rc", SLOW_STARTUP)] {
            let Some(fixture) = Fixture::new(kind, extra) else {
                continue;
            };
            let owner = fixture.owner();
            fixture.replay(&owner, "true");
            for route in ["user", "clean", "snapshot"] {
                let mut samples: Vec<Duration> = (0..RUNS)
                    .map(|_| {
                        let started = Instant::now();
                        match route {
                            "user" => fixture.run(ShellProfile::User, "true"),
                            "clean" => fixture.run(ShellProfile::Clean, "true"),
                            _ => fixture.replay(&owner, "true"),
                        };
                        started.elapsed()
                    })
                    .collect();
                samples.sort();
                eprintln!(
                    "measure shell={} startup={label} route={route} runs={RUNS} median_ms={:.1} p90_ms={:.1} min_ms={:.1}",
                    kind.name(),
                    samples[RUNS / 2].as_secs_f64() * 1000.0,
                    samples[RUNS * 9 / 10].as_secs_f64() * 1000.0,
                    samples[0].as_secs_f64() * 1000.0,
                );
            }
        }
    }
}
