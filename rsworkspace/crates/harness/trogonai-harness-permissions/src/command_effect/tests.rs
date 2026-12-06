use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

fn expect_direct(command: &str, target_os: TargetOs) -> DirectReadOnlyPlan {
    match plan(command, "/workspace", false, target_os) {
        Admission::DirectReadOnly(direct) => direct,
        Admission::ApprovalRequired(reason) => {
            panic!("expected direct plan for {command:?}, got {reason:?}")
        }
    }
}

fn expect_approval(command: &str, background: bool, target_os: TargetOs, expected: ApprovalReason) {
    match plan(command, "/workspace", background, target_os) {
        Admission::DirectReadOnly(_) => panic!("expected approval for {command:?}"),
        Admission::ApprovalRequired(reason) => {
            assert_eq!(reason, expected, "for {command:?}");
        }
    }
}

fn expect_argv(expected: &[&str], actual: &[String]) {
    assert_eq!(expected.len(), actual.len(), "argv length for {actual:?}");
    for (expected_arg, actual_arg) in expected.iter().zip(actual) {
        assert_eq!(expected_arg, actual_arg);
    }
}

fn append_shell_single_quoted(command: &mut String, value: &str) {
    assert!(!value.contains('\''), "a quoted case cannot contain a quote");
    command.push('\'');
    command.push_str(value);
    command.push('\'');
}

fn build_printf_command(format: &str, data: &[&str]) -> String {
    let mut command = String::from("printf ");
    append_shell_single_quoted(&mut command, format);
    for value in data {
        command.push(' ');
        append_shell_single_quoted(&mut command, value);
    }
    command
}

mod constants;
use constants::{DATA_CLASSES, ONE_DATA_FORMATS, REJECTED_FORMATS, ZERO_DATA_FORMATS};

#[test]
fn planner_canonicalizes_pwd_to_a_fixed_physical_path() {
    let direct = expect_direct("pwd", TargetOs::MacOs);
    assert_eq!(direct.cwd, "/workspace");
    assert_eq!(direct.stages.len(), 1);
    assert_eq!(direct.stages[0].executable, "/bin/pwd");
    expect_argv(&["/bin/pwd", "-P"], &direct.stages[0].argv);
    assert_eq!(direct.stages[0].environment_profile, EnvironmentProfile::BasicReadOnly);
}

#[test]
fn planner_admits_the_reviewed_direct_command_matrix() {
    let cases = [
        r"printf 'hello\n'",
        "printf x",
        "printf '%%'",
        "printf '%s' '--help'",
        "printf '%s%s' one two",
        "printf '$(touch x)'",
        "pwd",
        "pwd -P",
        "ls",
        "ls src",
        "ls -la src",
        "ls -- -option-looking-path",
        "wc",
        "wc -Lclmw",
        "cat",
        "head",
        "head -n 20",
        "tail -n 20",
        "grep -n TODO",
        "grep -Fi -- '-needle'",
        "git status",
        "git status --short --branch",
        "git diff --stat",
        "git diff --name-only -- src",
        "git log --oneline -n 5",
        "git log --max-count=20 -- src",
        "printf x | wc -c",
        "git status --short | wc -l",
    ];
    for command in cases {
        let _ = expect_direct(command, TargetOs::MacOs);
    }

    expect_approval(
        "wc -c < input.txt",
        false,
        TargetOs::Linux,
        ApprovalReason::UnsupportedInputRedirect,
    );
}

#[test]
fn planner_returns_stable_reasons_for_approval_bearing_forms() {
    let cases: [(&str, ApprovalReason, TargetOs); 82] = [
        ("touch created.txt", ApprovalReason::FilesystemWrite, TargetOs::MacOs),
        ("printf x>created.txt", ApprovalReason::FilesystemWrite, TargetOs::MacOs),
        (
            "printf x >> created.txt",
            ApprovalReason::FilesystemWrite,
            TargetOs::MacOs,
        ),
        (
            "printf x 2>errors.txt",
            ApprovalReason::FilesystemWrite,
            TargetOs::MacOs,
        ),
        ("cat <> state.txt", ApprovalReason::FilesystemWrite, TargetOs::MacOs),
        ("rm file", ApprovalReason::FilesystemWrite, TargetOs::MacOs),
        (
            "curl https://example.com",
            ApprovalReason::NetworkAccess,
            TargetOs::MacOs,
        ),
        (
            r#"printf "$(touch created.txt)""#,
            ApprovalReason::DynamicShell,
            TargetOs::MacOs,
        ),
        (
            "printf `touch created.txt`",
            ApprovalReason::DynamicShell,
            TargetOs::MacOs,
        ),
        (
            "cat <(touch created.txt)",
            ApprovalReason::DynamicShell,
            TargetOs::MacOs,
        ),
        (
            "git status && touch created.txt",
            ApprovalReason::UnsupportedShell,
            TargetOs::MacOs,
        ),
        (
            "printf x | tee created.txt",
            ApprovalReason::UnknownCommand,
            TargetOs::MacOs,
        ),
        (
            "printf x | wc -c < input.txt",
            ApprovalReason::UnsupportedInputRedirect,
            TargetOs::Linux,
        ),
        ("sh -c 'printf x'", ApprovalReason::ProcessOrSystem, TargetOs::MacOs),
        ("PATH=/tmp ls", ApprovalReason::DynamicShell, TargetOs::MacOs),
        ("pwd -L", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("pwd extra", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("ls -R", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("ls -L linked-dir", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        (
            "ls --color=always",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        ("ls -e", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("wc -c input.txt", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("wc -c /dev/null", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("wc -c fifo", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        (
            "wc --files0-from=paths",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        (
            "git -C other status",
            ApprovalReason::CommandOwnedInput,
            TargetOs::MacOs,
        ),
        (
            "git push origin HEAD",
            ApprovalReason::CommandOwnedInput,
            TargetOs::MacOs,
        ),
        (
            "git status --ignored",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        (
            "git status --short -- src",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        (
            "git diff --ext-diff",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        ("git diff HEAD", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("git log -p", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("git log -n 1001", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        (
            "git log --format='%x00'",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        ("cat -n README.md", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("cat README.md", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        (
            "cat /tmp/.ssh/id_ed25519",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        ("head README.md", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        (
            "head -n 20 README.md",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        (
            "head -n -1 README.md",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        (
            "head -n 10001 README.md",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        ("tail app.log", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("tail -f app.log", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("grep TODO src", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        (
            "grep token /tmp/.env",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        ("grep -r TODO src", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("grep -e TODO src", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("grep -n", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("unknown-reader file", ApprovalReason::UnknownCommand, TargetOs::MacOs),
        (
            "wc -c < input.txt",
            ApprovalReason::UnsupportedInputRedirect,
            TargetOs::MacOs,
        ),
        (
            "wc -c < input.txt",
            ApprovalReason::UnsupportedInputRedirect,
            TargetOs::Linux,
        ),
        (r#"printf "$HOME""#, ApprovalReason::DynamicShell, TargetOs::MacOs),
        (r#"printf "$x""#, ApprovalReason::DynamicShell, TargetOs::MacOs),
        (r#"printf "a\q""#, ApprovalReason::UnsupportedShell, TargetOs::MacOs),
        ("printf $'x'", ApprovalReason::DynamicShell, TargetOs::MacOs),
        ("printf x # comment", ApprovalReason::UnsupportedShell, TargetOs::MacOs),
        ("printf", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("printf ''", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("printf '' x", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("printf --help", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("printf --", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("printf %q x", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        (
            r"printf %b '\x41'",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        ("printf %d 1.5", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("printf '%100s' x", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        (
            r"printf 'hello\n' extra",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        ("printf %% extra", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        ("printf '%s'", ApprovalReason::UnsupportedArgument, TargetOs::MacOs),
        (
            "printf '%s%s' one",
            ApprovalReason::UnsupportedArgument,
            TargetOs::MacOs,
        ),
        (r"printf x\ y", ApprovalReason::UnsupportedShell, TargetOs::MacOs),
        ("printf x \\\n y", ApprovalReason::UnsupportedShell, TargetOs::MacOs),
        (
            "wc -c < first.txt < second.txt",
            ApprovalReason::UnsupportedInputRedirect,
            TargetOs::Linux,
        ),
        (
            "pwd < input.txt",
            ApprovalReason::UnsupportedInputRedirect,
            TargetOs::Linux,
        ),
        (
            "printf x < input.txt",
            ApprovalReason::UnsupportedInputRedirect,
            TargetOs::Linux,
        ),
        (
            "ls < input.txt",
            ApprovalReason::UnsupportedInputRedirect,
            TargetOs::Linux,
        ),
        ("printf x\r|wc -c", ApprovalReason::UnsupportedShell, TargetOs::MacOs),
        ("ls alpha\rbeta", ApprovalReason::UnsupportedShell, TargetOs::MacOs),
        ("printf 'x\ry'", ApprovalReason::UnsupportedShell, TargetOs::MacOs),
        ("printf *.txt", ApprovalReason::DynamicShell, TargetOs::MacOs),
        ("printf ~", ApprovalReason::DynamicShell, TargetOs::MacOs),
        (
            "printf 'unterminated",
            ApprovalReason::UnsupportedShell,
            TargetOs::MacOs,
        ),
        ("", ApprovalReason::UnknownCommand, TargetOs::MacOs),
    ];

    for (command, reason, target_os) in cases {
        expect_approval(command, false, target_os, reason);
    }
}

#[test]
fn planner_preserves_quoted_shell_metacharacters_as_literal_argv() {
    let cases = [
        ("printf '%s' '<'", "<"),
        ("printf '%s' '>'", ">"),
        ("printf '%s' '|'", "|"),
        ("printf '%s' ';'", ";"),
        ("printf '%s' '&'", "&"),
    ];
    for (command, expected) in cases {
        let direct = expect_direct(command, TargetOs::Linux);
        expect_argv(&["/usr/bin/printf", "--", "%s", expected], &direct.stages[0].argv);
    }

    expect_approval(
        "wc -c '<' /etc/passwd",
        false,
        TargetOs::Linux,
        ApprovalReason::UnsupportedArgument,
    );
}

#[test]
fn planner_enforces_background_and_platform_boundaries() {
    expect_approval("pwd", true, TargetOs::MacOs, ApprovalReason::BackgroundProcess);
    expect_approval("pwd", false, TargetOs::Other, ApprovalReason::UnsupportedPlatform);
}

#[test]
fn planner_bounds_direct_pipelines_at_eight_stages() {
    let accepted = "printf x | wc -c | wc -c | wc -c | wc -c | wc -c | wc -c | wc -c";
    let direct = expect_direct(accepted, TargetOs::Linux);
    assert_eq!(direct.stages.len(), MAX_DIRECT_PIPELINE_STAGES);

    let rejected = format!("{accepted} | wc -c");
    expect_approval(&rejected, false, TargetOs::Linux, ApprovalReason::ProcessOrSystem);
}

#[test]
fn planner_canonicalizes_target_policies_and_per_stage_environments() {
    let direct = expect_direct("ls -la src | wc -c", TargetOs::Linux);

    assert_eq!(direct.stages.len(), 2);
    assert_eq!(direct.stages[0].executable, "/bin/ls");
    expect_argv(&["/bin/ls", "-q", "-n", "-a", "--", "src"], &direct.stages[0].argv);
    assert_eq!(direct.stages[0].environment_profile, EnvironmentProfile::BasicReadOnly);

    assert_eq!(direct.stages[1].executable, "/usr/bin/wc");
    assert_eq!(direct.stages[1].argv[1], "-c");
    assert_eq!(direct.stages[1].environment_profile, EnvironmentProfile::BasicReadOnly);
}

#[test]
fn planner_pins_read_only_git_inspection_to_hardened_argv_and_environment() {
    let direct = expect_direct("git diff --name-only -- src", TargetOs::Linux);
    let stage = &direct.stages[0];

    assert_eq!(stage.environment_profile, EnvironmentProfile::GitReadOnly);
    assert_eq!(stage.executable, "/usr/bin/git");
    expect_argv(
        &[
            "/usr/bin/git",
            "--no-pager",
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "log.showSignature=false",
            "-c",
            "gpg.program=/usr/bin/false",
            "-c",
            "gpg.openpgp.program=/usr/bin/false",
            "-c",
            "gpg.ssh.program=/usr/bin/false",
            "-c",
            "gpg.x509.program=/usr/bin/false",
            "-c",
            "protocol.allow=never",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
            "--color=never",
            "--name-only",
            "--",
            "src",
        ],
        &stage.argv,
    );
}

#[test]
fn planner_limits_bounded_readers_to_pipeline_input() {
    let cases: [(&str, &[&str]); 4] = [
        ("cat", &["/bin/cat"]),
        ("head -n 25", &["/usr/bin/head", "-n", "25"]),
        ("tail", &["/usr/bin/tail", "-n", "10"]),
        ("grep -Fin needle", &["/usr/bin/grep", "-F", "-i", "-n", "--", "needle"]),
    ];
    for (command, expected) in cases {
        let direct = expect_direct(command, TargetOs::MacOs);
        let stage = &direct.stages[0];
        assert_eq!(stage.environment_profile, EnvironmentProfile::BasicReadOnly);
        expect_argv(expected, &stage.argv);
    }
}

#[test]
fn planner_target_policies_use_reviewed_absolute_executables_and_argv() {
    for (target_os, supported) in [
        (TargetOs::MacOs, SupportedOs::MacOs),
        (TargetOs::Linux, SupportedOs::Linux),
    ] {
        let printf = printf_policy(supported);
        assert_eq!(printf.executable, "/usr/bin/printf");
        assert_eq!(
            printf.format_language,
            PrintfFormatLanguage::PortableLiteralNewlinePercentString
        );

        let ls = ls_policy(supported);
        assert_eq!(ls.executable, "/bin/ls");
        assert_eq!(ls.forced_argv, ["-q"]);
        assert_eq!(ls.symlink_semantics, LsSymlinkSemantics::PlatformDefault);

        for command in ["printf x", "pwd", "ls -1aAdFlnp", "wc -Lclmw"] {
            let direct = expect_direct(command, target_os);
            for stage in &direct.stages {
                assert!(stage.executable.starts_with('/'));
                assert_eq!(stage.executable, stage.argv[0]);
                assert_eq!(stage.environment_profile, EnvironmentProfile::BasicReadOnly);
                for arg in &stage.argv {
                    assert!(!matches!(arg.as_str(), "sh" | "bash" | "cmd" | "just-bash"));
                    assert!(arg != "-P" || stage.executable == "/bin/pwd");
                }
            }
        }
    }
}

#[test]
fn planner_accepts_every_reviewed_wc_flag_and_rejects_every_operand() {
    for command in [
        "wc",
        "wc -L",
        "wc -c",
        "wc -l",
        "wc -m",
        "wc -w",
        "wc -Lclmw",
        "wc -L -c -l -m -w",
    ] {
        let _ = expect_direct(command, TargetOs::Linux);
    }

    for command in [
        "wc file",
        "wc -c file",
        "wc /dev/null",
        "wc fifo",
        "wc --",
        "wc --bytes",
    ] {
        expect_approval(command, false, TargetOs::Linux, ApprovalReason::UnsupportedArgument);
    }
}

#[test]
fn planner_implements_the_total_portable_printf_grammar() {
    for command in [
        "printf x",
        "printf 'hello world'",
        r"printf 'hello\n'",
        "printf '%%%%'",
        "printf '%s' ''",
        "printf '%s' '-leading'",
        "printf '%s' '100%'",
        r"printf '%s' '\x41'",
        "printf '%s' 'caf\u{e9}'",
        "printf '%s%s' one two",
        r"printf 'a\n%%:%s' value",
        r#"printf 'a'"b""#,
    ] {
        let _ = expect_direct(command, TargetOs::MacOs);
    }

    for command in [
        "printf ''",
        "printf '-x'",
        "printf '%s'",
        "printf x extra",
        "printf '%s' one two",
        "printf '%s%s' one",
        "printf '%b' x",
        "printf '%q' x",
        "printf '%d' 1",
        "printf '%-s' x",
        "printf '%1s' x",
        "printf '%.1s' x",
        "printf '%1$s' x",
        r"printf '\t'",
        r"printf '\c'",
        r"printf '\101'",
        r"printf '\x41'",
        "printf '%'",
        r"printf '\'",
    ] {
        expect_approval(command, false, TargetOs::MacOs, ApprovalReason::UnsupportedArgument);
    }
}

#[test]
fn planner_generated_printf_grammar_accepts_only_exact_productions_and_data_counts() {
    for format in ZERO_DATA_FORMATS {
        let command = build_printf_command(format, &[]);
        let _ = expect_direct(&command, TargetOs::MacOs);

        let surplus = build_printf_command(format, &[DATA_CLASSES[0]]);
        expect_approval(&surplus, false, TargetOs::MacOs, ApprovalReason::UnsupportedArgument);
    }

    for format in ONE_DATA_FORMATS {
        for data in DATA_CLASSES {
            let command = build_printf_command(format, &[data]);
            let _ = expect_direct(&command, TargetOs::Linux);
        }

        let missing = build_printf_command(format, &[]);
        expect_approval(&missing, false, TargetOs::Linux, ApprovalReason::UnsupportedArgument);
        let surplus = build_printf_command(format, &[DATA_CLASSES[0], DATA_CLASSES[1]]);
        expect_approval(&surplus, false, TargetOs::Linux, ApprovalReason::UnsupportedArgument);
    }

    for first in DATA_CLASSES {
        for second in DATA_CLASSES {
            let command = build_printf_command("%s:%s", &[first, second]);
            let _ = expect_direct(&command, TargetOs::MacOs);
        }
    }

    for format in REJECTED_FORMATS {
        let command = build_printf_command(format, &["x"]);
        expect_approval(&command, false, TargetOs::MacOs, ApprovalReason::UnsupportedArgument);
    }
}

#[test]
fn planner_printf_data_cannot_be_parsed_as_options() {
    for target_os in [TargetOs::MacOs, TargetOs::Linux] {
        for data in ["--help", "--version", "--", "-x"] {
            let command = build_printf_command("%s", &[data]);
            let direct = expect_direct(&command, target_os);
            expect_argv(&["/usr/bin/printf", "--", "%s", data], &direct.stages[0].argv);
        }
    }
}

#[test]
fn planner_preserves_accepted_printf_argv_exactly() {
    let direct = expect_direct("printf '%s%s' '-x' 'caf\u{e9}'", TargetOs::MacOs);
    expect_argv(
        &["/usr/bin/printf", "--", "%s%s", "-x", "caf\u{e9}"],
        &direct.stages[0].argv,
    );
}

#[cfg(unix)]
fn host_target_os() -> Option<TargetOs> {
    if cfg!(target_os = "macos") {
        Some(TargetOs::MacOs)
    } else if cfg!(target_os = "linux") {
        Some(TargetOs::Linux)
    } else {
        None
    }
}

#[cfg(unix)]
fn run_planned(argv: &[String], cwd: Option<&std::path::Path>) -> std::process::Output {
    let mut process = std::process::Command::new(&argv[0]);
    process.args(&argv[1..]);
    if let Some(cwd) = cwd {
        process
            .current_dir(cwd)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("LANG", "C");
    }
    process.output().expect("the planned argv runs")
}

#[cfg(unix)]
fn expect_native_printf_equivalent(command: &str, target_os: TargetOs) {
    let direct = expect_direct(command, target_os);
    let shell = std::process::Command::new("/bin/sh")
        .args(["-lc", command])
        .output()
        .expect("the shell runs");
    let native = run_planned(&direct.stages[0].argv, None);

    assert_eq!(shell.status.code(), native.status.code(), "status for {command:?}");
    assert_eq!(shell.stdout, native.stdout, "stdout for {command:?}");
    assert_eq!(shell.stderr, native.stderr, "stderr for {command:?}");
}

#[cfg(unix)]
#[test]
fn planner_native_printf_forms_match_shell_visible_execution() {
    let Some(target_os) = host_target_os() else {
        return;
    };

    for command in [
        "printf x",
        r"printf 'hello\n'",
        "printf '%%'",
        "printf '%s' '--help'",
        "printf '%s' '--version'",
        "printf '%s' '--'",
        "printf '%s' '-x'",
        "printf '%s%s' one two",
        "printf '%s' 'caf\u{e9}'",
    ] {
        expect_native_printf_equivalent(command, target_os);
    }
}

#[cfg(unix)]
#[test]
fn planner_generated_native_printf_matrix_matches_shell_bytes_status_and_stderr() {
    let Some(target_os) = host_target_os() else {
        return;
    };

    for format in ZERO_DATA_FORMATS {
        let command = build_printf_command(format, &[]);
        expect_native_printf_equivalent(&command, target_os);
    }
    for format in ONE_DATA_FORMATS {
        for data in DATA_CLASSES {
            let command = build_printf_command(format, &[data]);
            expect_native_printf_equivalent(&command, target_os);
        }
    }
    for first in DATA_CLASSES {
        for second in DATA_CLASSES {
            let command = build_printf_command("%s:%s", &[first, second]);
            expect_native_printf_equivalent(&command, target_os);
        }
    }
}

#[cfg(unix)]
struct TempTree {
    root: std::path::PathBuf,
}

#[cfg(unix)]
impl TempTree {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let ordinal = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("trogonai-command-effect-{label}-{stamp}-{ordinal}"));
        std::fs::create_dir_all(&root).expect("the temporary directory is writable");
        Self { root }
    }
}

#[cfg(unix)]
impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[cfg(unix)]
#[test]
fn planner_native_ls_policy_preserves_reviewed_target_behavior() {
    let Some(target_os) = host_target_os() else {
        return;
    };

    let tree = TempTree::new("ls-policy");
    let written = "the temporary tree is writable";
    std::fs::write(tree.root.join("file"), "file").expect(written);
    std::fs::create_dir(tree.root.join("real-dir")).expect(written);
    std::fs::write(tree.root.join("real-dir/inside"), "inside").expect(written);
    std::fs::write(tree.root.join("-option-looking"), "").expect(written);
    std::fs::write(tree.root.join("\u{1b}hostile"), "").expect(written);
    std::os::unix::fs::symlink("file", tree.root.join("file-link")).expect(written);
    std::os::unix::fs::symlink("real-dir", tree.root.join("dir-link")).expect(written);

    let cwd = std::fs::canonicalize(&tree.root).expect("the temporary tree resolves");

    let cases: [(&str, Option<&str>, bool); 7] = [
        ("ls real-dir", Some("inside\n"), true),
        ("ls file-link", Some("file-link\n"), true),
        ("ls dir-link", Some("inside\n"), true),
        ("ls -d dir-link", Some("dir-link\n"), true),
        ("ls -F file-link dir-link", Some("dir-link@\nfile-link@\n"), true),
        ("ls -- -option-looking", Some("-option-looking\n"), true),
        ("ls missing", None, false),
    ];
    for (command, expected_stdout, succeeds) in cases {
        let direct = expect_direct(command, target_os);
        let result = run_planned(&direct.stages[0].argv, Some(&cwd));
        assert_eq!(result.status.success(), succeeds, "status for {command:?}");
        if let Some(expected) = expected_stdout {
            assert_eq!(
                String::from_utf8_lossy(&result.stdout),
                expected,
                "stdout for {command:?}"
            );
            assert!(result.stderr.is_empty(), "stderr for {command:?}");
        } else {
            assert!(!result.stderr.is_empty(), "stderr for {command:?}");
        }
    }

    let hostile = expect_direct("ls '\u{1b}missing'", target_os);
    let hostile_result = run_planned(&hostile.stages[0].argv, Some(&cwd));
    assert!(hostile_result.stdout.is_empty());
    assert!(!hostile_result.stderr.is_empty());
    assert!(!hostile_result.stderr.contains(&0x1b));

    let bare = expect_direct("ls", target_os);
    let bare_result = run_planned(&bare.stages[0].argv, Some(&cwd));
    assert!(bare_result.stderr.is_empty());
    let bare_stdout = String::from_utf8(bare_result.stdout).expect("ls -q emits ascii-safe text");
    assert!(bare_stdout.contains("?hostile\n"));
    assert!(!bare_stdout.contains('\u{1b}'));
    for entry in ["-option-looking\n", "dir-link\n", "file\n", "file-link\n", "real-dir\n"] {
        assert!(bare_stdout.contains(entry), "missing {entry:?}");
    }

    let numeric = expect_direct("ls -l file", target_os);
    let numeric_stage = &numeric.stages[0];
    expect_argv(&["/bin/ls", "-q", "-n", "--", "file"], &numeric_stage.argv);
    let numeric_result = run_planned(&numeric_stage.argv, Some(&cwd));
    assert!(numeric_result.stderr.is_empty());
    let numeric_stdout = String::from_utf8(numeric_result.stdout).expect("ls -n emits text");
    assert!(numeric_stdout.ends_with(" file\n"));
    let mut fields = numeric_stdout.split_whitespace();
    let owner = fields.nth(2).expect("ls -n names an owner");
    let group = fields.next().expect("ls -n names a group");
    owner.parse::<u64>().expect("ls -n reports a numeric owner");
    group.parse::<u64>().expect("ls -n reports a numeric group");
}

#[test]
fn planner_bounds_ls_operands_at_sixty_four() {
    let mut accepted = String::from("ls");
    for index in 0..MAX_LS_OPERANDS {
        accepted.push_str(&format!(" path-{index}"));
    }

    let _ = expect_direct(&accepted, TargetOs::Linux);

    accepted.push_str(" overflow");
    expect_approval(&accepted, false, TargetOs::Linux, ApprovalReason::UnsupportedArgument);
}

#[test]
fn known_reversible_auto_commands_exclude_destructive_and_hidden_effects() {
    for command in [
        "node -v",
        "node -v && npm -v",
        "which node npm && node -v",
        "git status --short --branch",
        "git remote -v",
        "git worktree list --porcelain",
        "git fetch origin main",
        "git fetch --all --tags --depth=1 -- origin main",
        "git fetch --recurse-submodules=on-demand",
        "git fetch -- --upload-pack=x",
        "git fetch https://example.com/repository main",
        "git fetch HTTPS://example.com/repository",
        "git fetch ssh://git@example.com/repository.git",
        "git fetch git@example.com:repository.git",
        "git fetch file:///tmp/repository",
        "git fetch ../other main",
        "npm install 2>&1",
        "npm run dev",
        "zig build test",
        "bun test",
    ] {
        assert!(
            known_reversible_auto_command(command, false),
            "{command:?} should be reversible"
        );
    }
    for command in [
        "rm -rf .",
        "git rm -r netlify",
        "git push origin HEAD",
        "cat ~/.ssh/id_rsa",
        "sh -c 'npm install'",
        "npm exec -- rm -rf .",
        "npm install --prefix=/tmp/global",
        "npm install --location global",
        "git fetch --prune origin",
        "git fetch '&&' git status --prune",
        "git fetch \\&\\& git status --prune",
        "git status #note",
        "npm test #note",
        "git fetch --upload-pack=x .",
        "git fetch --upl=x .",
        "git fetch --upload-pack x .",
        "git fetch -p",
        "git fetch --filter=blob:none",
        "git fetch ^nomatch .",
        "git fetch --prun#e",
        "git fetch probe::x",
        "git fetch ext::sh",
        "git fetch 'probe.v2+x::y' main",
        "git fetch -- probe::x",
        "git fetch origin -- probe::x",
        "git fetch --multiple origin probe::x",
        "git fetch probe://host/repository",
        "git fetch PROBE://host/repository",
        "git fetch ftp://host/repository",
        "npm install react@^18",
        "npm test x##",
    ] {
        assert!(
            !known_reversible_auto_command(command, false),
            "{command:?} should require review"
        );
    }
    assert!(!known_reversible_auto_command("npm run dev", true));
}
