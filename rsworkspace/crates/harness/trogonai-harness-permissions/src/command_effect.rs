//! What a shell command would do, decided without running it.
//!
//! The planner answers one question: can this command line be executed
//! directly, as a fixed argv on a reviewed executable, with no shell in the
//! loop and no effect beyond reading. Anything it cannot fully account for
//! becomes an [`ApprovalReason`] rather than a guess, so a plan it does return
//! is a complete description of what will run.

use trogonai_harness_workspace::{GitSubcommand, REPOSITORY_PROGRAMS_OFF};

use crate::command_lex;

mod filters;
mod find;
#[cfg(test)]
mod reviewed_programs_tests;

mod constants;
pub use constants::MAX_DIRECT_PIPELINE_STAGES;
use constants::{
    BUILTIN_GIT_URL_SCHEMES, DIRECT_GIT_TRANSPORTS_OFF, MAX_COMMAND_BYTES, MAX_GIT_LOG_COUNT, MAX_GIT_PATHSPECS,
    MAX_LINE_COUNT, MAX_LS_OPERANDS, REVERSIBLE_GIT_FETCH_FLAGS, REVERSIBLE_GIT_FETCH_VALUE_OPTIONS,
};

/// The operating system a plan is being built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOs {
    /// macOS.
    MacOs,
    /// Linux.
    Linux,
    /// Anything else, which this planner has no reviewed policy for.
    Other,
}

impl From<trogonai_harness_host::OperatingSystem> for TargetOs {
    fn from(os: trogonai_harness_host::OperatingSystem) -> Self {
        match os {
            trogonai_harness_host::OperatingSystem::MacOs => Self::MacOs,
            trogonai_harness_host::OperatingSystem::Linux => Self::Linux,
            trogonai_harness_host::OperatingSystem::Windows
            | trogonai_harness_host::OperatingSystem::Wasi
            | trogonai_harness_host::OperatingSystem::Other => Self::Other,
        }
    }
}

impl TargetOs {
    /// The operating system this binary was built for.
    #[must_use]
    pub fn current() -> Self {
        trogonai_harness_host::Target::current().operating_system().into()
    }

    /// The name this platform answers to in a review packet.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Linux => "linux",
            Self::Other => "other",
        }
    }

    const fn supported(self) -> Option<SupportedOs> {
        match self {
            Self::MacOs => Some(SupportedOs::MacOs),
            Self::Linux => Some(SupportedOs::Linux),
            Self::Other => None,
        }
    }
}

/// Returns true only for a small parsed set of ordinary development commands
/// whose effects are expected and recoverable in auto mode.
///
/// Unknown syntax, dynamic shell expansion, publication, deletion, and wrappers
/// remain on the normal review path.
#[must_use]
pub fn known_reversible_auto_command(command: &str, background: bool) -> bool {
    if background {
        return false;
    }
    let trimmed = command.trim_matches(|ch| matches!(ch, ' ' | '\t'));
    if trimmed.is_empty() || trimmed.len() > MAX_COMMAND_BYTES || trimmed.contains('\n') || trimmed.contains('\r') {
        return false;
    }

    let argv = match command_lex::tokenize_argv(trimmed) {
        Ok(argv) => argv,
        Err(_) => return false,
    };
    if argv.is_empty() {
        return false;
    }

    let mut stage_start = 0;
    let mut index = 0;
    while index <= argv.len() {
        let at_end = index == argv.len();
        if !at_end && argv[index].raw != "&&" {
            if is_unsupported_auto_control_operator(&argv[index]) {
                return false;
            }
            index += 1;
            continue;
        }
        if !reversible_auto_stage(&argv[stage_start..index]) {
            return false;
        }
        stage_start = index + 1;
        index += 1;
    }
    true
}

fn is_unsupported_auto_operator(token: &command_lex::ArgvToken<'_>) -> bool {
    is_unsupported_auto_control_operator(token)
        || (!token.quoted && command_lex::redirection_kind(&token.value).is_some())
}

fn is_unsupported_auto_control_operator(token: &command_lex::ArgvToken<'_>) -> bool {
    if token.quoted {
        return false;
    }
    if token.raw == "&&" {
        return false;
    }
    matches!(token.value.as_str(), "|" | "||" | "&" | ";" | "(" | ")" | "{" | "}")
}

fn reversible_auto_stage(raw_tokens: &[command_lex::ArgvToken<'_>]) -> bool {
    let mut tokens = raw_tokens;
    if tokens.len() >= 3
        && tokens[tokens.len() - 3].raw == "2"
        && tokens[tokens.len() - 3].end == tokens[tokens.len() - 2].start
        && !tokens[tokens.len() - 2].quoted
        && !tokens[tokens.len() - 1].quoted
        && tokens[tokens.len() - 2].value == ">&"
        && tokens[tokens.len() - 1].value == "1"
    {
        tokens = &tokens[..tokens.len() - 3];
    }
    if tokens.is_empty() {
        return false;
    }
    for token in tokens {
        if is_unsupported_auto_operator(token)
            || token_has_dynamic_shell_syntax(token.raw)
            || token.raw.starts_with('#')
        {
            return false;
        }
    }

    let executable = tokens[0].value.as_str();
    let words = &tokens[1..];
    if executable == "node" {
        return words.len() == 1 && is_version_flag(&words[0].value);
    }
    if executable == "which" {
        return !words.is_empty() && all_operands(words);
    }
    if executable == "git" {
        return reversible_git(words);
    }
    if executable == "npm" {
        return reversible_npm(words);
    }
    if matches!(executable, "bun" | "pnpm" | "yarn") {
        return reversible_package_runner(words);
    }
    if executable == "zig" {
        return !words.is_empty() && words[0].value == "build";
    }
    false
}

fn token_has_dynamic_shell_syntax(raw: &str) -> bool {
    raw.bytes().any(|byte| {
        matches!(
            byte,
            b'$' | b'`' | b'*' | b'?' | b'[' | b'~' | b'^' | b'#' | b'\n' | b'\r' | b';' | b'(' | b')' | b'{' | b'}'
        )
    })
}

fn is_version_flag(value: &str) -> bool {
    matches!(value, "-v" | "--version")
}

fn all_operands(tokens: &[command_lex::ArgvToken<'_>]) -> bool {
    tokens
        .iter()
        .all(|token| !token.value.is_empty() && !token.value.starts_with('-'))
}

fn reversible_git(words: &[command_lex::ArgvToken<'_>]) -> bool {
    if words.is_empty() {
        return false;
    }
    let subcommand = words[0].value.as_str();
    if subcommand == "status" {
        return true;
    }
    if subcommand == "remote" {
        return words.len() == 2 && words[1].value == "-v";
    }
    if subcommand == "worktree" {
        return words.len() >= 2 && words[1].value == "list";
    }
    if subcommand == "fetch" {
        return reversible_git_fetch(&words[1..]);
    }
    false
}

fn reversible_git_fetch(words: &[command_lex::ArgvToken<'_>]) -> bool {
    let mut options_ended = false;
    for word in words {
        let value = word.value.as_str();
        if !options_ended && value == "--" {
            options_ended = true;
            continue;
        }
        if !options_ended && value.starts_with('-') {
            if !is_reversible_git_fetch_option(value) {
                return false;
            }
            continue;
        }
        if names_git_remote_helper(value) {
            return false;
        }
    }
    true
}

fn names_git_remote_helper(value: &str) -> bool {
    let name_len = value
        .bytes()
        .enumerate()
        .take_while(|(index, byte)| byte.is_ascii_alphanumeric() || (*index > 0 && matches!(byte, b'+' | b'-' | b'.')))
        .count();
    if name_len == 0 {
        return false;
    }
    let (name, rest) = value.split_at(name_len);
    if rest.starts_with("::") {
        return true;
    }
    rest.starts_with("://")
        && !BUILTIN_GIT_URL_SCHEMES
            .iter()
            .any(|scheme| name.eq_ignore_ascii_case(scheme))
}

fn is_reversible_git_fetch_option(value: &str) -> bool {
    REVERSIBLE_GIT_FETCH_FLAGS.contains(&value)
        || REVERSIBLE_GIT_FETCH_VALUE_OPTIONS
            .iter()
            .any(|prefix| value.starts_with(prefix))
}

fn reversible_npm(words: &[command_lex::ArgvToken<'_>]) -> bool {
    if words.len() == 1 && is_version_flag(&words[0].value) {
        return true;
    }
    if words.is_empty() {
        return false;
    }
    let subcommand = words[0].value.as_str();
    if matches!(subcommand, "install" | "i" | "ci" | "test") {
        return !has_global_package_flag(&words[1..]);
    }
    subcommand == "run" && words.len() >= 2
}

fn reversible_package_runner(words: &[command_lex::ArgvToken<'_>]) -> bool {
    if words.len() == 1 && is_version_flag(&words[0].value) {
        return true;
    }
    if words.is_empty() {
        return false;
    }
    let subcommand = words[0].value.as_str();
    if matches!(subcommand, "install" | "test") {
        return !has_global_package_flag(&words[1..]);
    }
    subcommand == "run" && words.len() >= 2
}

fn has_global_package_flag(words: &[command_lex::ArgvToken<'_>]) -> bool {
    words.iter().any(|word| {
        matches!(
            word.value.as_str(),
            "-g" | "--global" | "--location" | "--location=global" | "--prefix"
        ) || word.value.starts_with("--prefix=")
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SupportedOs {
    MacOs,
    Linux,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrintfFormatLanguage {
    PortableLiteralNewlinePercentString,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PrintfPolicy {
    executable: &'static str,
    format_language: PrintfFormatLanguage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LsSymlinkSemantics {
    PlatformDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LsPolicy {
    executable: &'static str,
    forced_argv: &'static [&'static str],
    symlink_semantics: LsSymlinkSemantics,
}

/// Why a command cannot run without a person approving it first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalReason {
    /// The command would write to the filesystem.
    FilesystemWrite,
    /// The command would reach the network.
    NetworkAccess,
    /// The command would start or signal other processes.
    ProcessOrSystem,
    /// The command was asked for as a background process.
    BackgroundProcess,
    /// The command's meaning depends on what a shell would expand.
    DynamicShell,
    /// The command uses shell syntax this planner does not model.
    UnsupportedShell,
    /// The target platform has no reviewed direct policy.
    UnsupportedPlatform,
    /// The command redirects its input from somewhere this planner cannot see.
    UnsupportedInputRedirect,
    /// The command carries an argument outside its reviewed grammar.
    UnsupportedArgument,
    /// The command chooses its own input rather than taking it from the pipe.
    CommandOwnedInput,
    /// The command is not one this planner knows.
    UnknownCommand,
    /// Planning itself could not complete.
    PlanningFailure,
}

impl ApprovalReason {
    /// The name this reason is written as in a trace line.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::FilesystemWrite => "filesystem_write",
            Self::NetworkAccess => "network_access",
            Self::ProcessOrSystem => "process_or_system",
            Self::BackgroundProcess => "background_process",
            Self::DynamicShell => "dynamic_shell",
            Self::UnsupportedShell => "unsupported_shell",
            Self::UnsupportedPlatform => "unsupported_platform",
            Self::UnsupportedInputRedirect => "unsupported_input_redirect",
            Self::UnsupportedArgument => "unsupported_argument",
            Self::CommandOwnedInput => "command_owned_input",
            Self::UnknownCommand => "unknown_command",
            Self::PlanningFailure => "planning_failure",
        }
    }
}

/// The environment a stage is allowed to see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvironmentProfile {
    /// The minimum a read-only utility needs.
    BasicReadOnly,
    /// The above plus what read-only git inspection needs.
    GitReadOnly,
}

/// One process in a direct plan, fully specified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectStage {
    /// Absolute path of the program to run.
    pub executable: &'static str,
    /// The complete argv, including `argv[0]`.
    pub argv: Vec<String>,
    /// The environment the stage runs with.
    pub environment_profile: EnvironmentProfile,
}

/// A command that can run directly, with every stage accounted for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectReadOnlyPlan {
    /// The command line this plan came from.
    pub command: String,
    /// The directory every stage runs in.
    pub cwd: String,
    /// The pipeline, in order.
    pub stages: Vec<DirectStage>,
}

/// What the planner decided about a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// The command may run directly, exactly as described.
    DirectReadOnly(DirectReadOnlyPlan),
    /// The command needs approval, for this reason.
    ApprovalRequired(ApprovalReason),
}

/// Decides whether a command line can run directly and read-only.
#[must_use]
pub fn plan(command: &str, resolved_cwd: &str, background: bool, target_os: TargetOs) -> Admission {
    if background {
        return Admission::ApprovalRequired(ApprovalReason::BackgroundProcess);
    }
    let Some(target_os) = target_os.supported() else {
        return Admission::ApprovalRequired(ApprovalReason::UnsupportedPlatform);
    };

    let trimmed = command.trim_matches([' ', '\t', '\n']);
    if trimmed.is_empty() {
        return Admission::ApprovalRequired(ApprovalReason::UnknownCommand);
    }
    if trimmed.len() > MAX_COMMAND_BYTES {
        return Admission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    }
    if let Some(reason) = validate_shell_shape(trimmed) {
        return Admission::ApprovalRequired(reason);
    }

    let Ok(segments) = command_lex::pipe_segments(trimmed) else {
        return Admission::ApprovalRequired(ApprovalReason::UnsupportedShell);
    };
    if segments.is_empty() {
        return Admission::ApprovalRequired(ApprovalReason::UnknownCommand);
    }
    if segments.len() > MAX_DIRECT_PIPELINE_STAGES {
        return Admission::ApprovalRequired(ApprovalReason::ProcessOrSystem);
    }

    let mut stages = Vec::with_capacity(segments.len());
    for segment in segments {
        if segment.text.is_empty() {
            return Admission::ApprovalRequired(ApprovalReason::UnsupportedShell);
        }

        let Ok(tokens) = command_lex::tokenize_argv(segment.text) else {
            return Admission::ApprovalRequired(ApprovalReason::UnsupportedShell);
        };
        match parse_stage(&tokens, target_os) {
            StageAdmission::ApprovalRequired(reason) => {
                return Admission::ApprovalRequired(reason);
            }
            StageAdmission::Direct(stage) => stages.push(stage),
        }
    }

    Admission::DirectReadOnly(DirectReadOnlyPlan {
        command: command.to_owned(),
        cwd: resolved_cwd.to_owned(),
        stages,
    })
}

enum StageAdmission {
    Direct(DirectStage),
    ApprovalRequired(ApprovalReason),
}

fn validate_shell_shape(command: &str) -> Option<ApprovalReason> {
    let bytes = command.as_bytes();
    if bytes.contains(&0) {
        return Some(ApprovalReason::UnsupportedShell);
    }
    if bytes.contains(&b'\r') {
        return Some(ApprovalReason::UnsupportedShell);
    }

    let mut in_single = false;
    let mut in_double = false;
    for (index, ch) in bytes.iter().copied().enumerate() {
        if in_single {
            if ch == b'\'' {
                in_single = false;
            }
            continue;
        }
        if in_double {
            if ch == b'"' {
                in_double = false;
                continue;
            }
            if ch == b'$' || ch == b'`' {
                return Some(ApprovalReason::DynamicShell);
            }
            if ch == b'\\' || ch == b'\n' {
                return Some(ApprovalReason::UnsupportedShell);
            }
            continue;
        }

        match ch {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'$' | b'`' | b'*' | b'?' | b'[' | b'~' => {
                return Some(ApprovalReason::DynamicShell);
            }
            b'\\' | b'#' | b';' | b'\n' | b'(' | b')' | b'{' | b'}' => {
                return Some(ApprovalReason::UnsupportedShell);
            }
            b'&' => {
                if index + 1 < bytes.len() && bytes[index + 1] == b'>' {
                    return Some(ApprovalReason::FilesystemWrite);
                }
                return Some(ApprovalReason::UnsupportedShell);
            }
            b'|' => {
                if index + 1 < bytes.len() && bytes[index + 1] == b'|' {
                    return Some(ApprovalReason::UnsupportedShell);
                }
            }
            b'>' => return Some(ApprovalReason::FilesystemWrite),
            b'<' if index + 1 < bytes.len() => match bytes[index + 1] {
                b'(' => return Some(ApprovalReason::DynamicShell),
                b'>' => return Some(ApprovalReason::FilesystemWrite),
                b'<' | b'&' => return Some(ApprovalReason::UnsupportedShell),
                _ => {}
            },
            _ => {}
        }
    }

    if in_single || in_double {
        Some(ApprovalReason::UnsupportedShell)
    } else {
        None
    }
}

fn parse_stage(tokens: &[command_lex::ArgvToken<'_>], target_os: SupportedOs) -> StageAdmission {
    let mut words: Vec<&str> = Vec::with_capacity(tokens.len());
    for token in tokens {
        if !token.quoted && token.value == "<" {
            return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedInputRedirect);
        }
        if is_operator_token(token) {
            return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedShell);
        }
        words.push(token.value.as_str());
    }

    if words.is_empty() {
        return StageAdmission::ApprovalRequired(ApprovalReason::UnknownCommand);
    }
    if words[0].contains('=') {
        return StageAdmission::ApprovalRequired(ApprovalReason::DynamicShell);
    }

    plan_family(&words, target_os)
}

fn is_operator_token(token: &command_lex::ArgvToken<'_>) -> bool {
    if token.quoted {
        return false;
    }
    matches!(token.value.as_str(), "|" | "||" | "&" | "&&" | ";")
        || command_lex::redirection_kind(&token.value).is_some()
}

fn plan_family(words: &[&str], target_os: SupportedOs) -> StageAdmission {
    let command = words[0];
    if is_filesystem_mutation(command) {
        return StageAdmission::ApprovalRequired(ApprovalReason::FilesystemWrite);
    }
    if is_network_command(command) {
        return StageAdmission::ApprovalRequired(ApprovalReason::NetworkAccess);
    }
    if is_process_or_system_command(command) {
        return StageAdmission::ApprovalRequired(ApprovalReason::ProcessOrSystem);
    }
    match command {
        "printf" => plan_printf(words, target_os),
        "pwd" => plan_pwd(words),
        "ls" => plan_ls(words, target_os),
        "wc" => plan_wc(words),
        "cat" => plan_cat(words),
        "head" => plan_head_or_tail(words, "/usr/bin/head"),
        "tail" => plan_head_or_tail(words, "/usr/bin/tail"),
        "grep" => plan_grep(words),
        "git" => plan_git(words),
        "true" => filters::plan_constant(words, "/usr/bin/true"),
        "false" => filters::plan_constant(words, "/usr/bin/false"),
        "find" => find::plan_find(words),
        "sort" => filters::plan_sort(words),
        "uniq" => filters::plan_uniq(words),
        "cut" => filters::plan_cut(words),
        _ => StageAdmission::ApprovalRequired(ApprovalReason::UnknownCommand),
    }
}

fn plan_printf(words: &[&str], target_os: SupportedOs) -> StageAdmission {
    let policy = printf_policy(target_os);
    if words.len() < 2 {
        return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    }
    let Some(conversions) = printf_string_conversion_count(words[1]) else {
        return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    };
    if words.len() - 2 != conversions {
        return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    }

    let mut argv = vec![policy.executable.to_owned(), "--".to_owned()];
    argv.extend(words[1..].iter().map(|word| (*word).to_owned()));
    StageAdmission::Direct(DirectStage {
        executable: policy.executable,
        argv,
        environment_profile: EnvironmentProfile::BasicReadOnly,
    })
}

const fn printf_policy(target_os: SupportedOs) -> PrintfPolicy {
    match target_os {
        SupportedOs::MacOs | SupportedOs::Linux => PrintfPolicy {
            executable: "/usr/bin/printf",
            format_language: PrintfFormatLanguage::PortableLiteralNewlinePercentString,
        },
    }
}

fn printf_string_conversion_count(format: &str) -> Option<usize> {
    let bytes = format.as_bytes();
    if bytes.is_empty() || bytes[0] == b'-' {
        return None;
    }

    let mut count = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        let ch = bytes[index];
        if !(0x20..=0x7e).contains(&ch) {
            return None;
        }
        if ch == b'\\' {
            if index + 1 >= bytes.len() || bytes[index + 1] != b'n' {
                return None;
            }
            index += 2;
            continue;
        }
        if ch == b'%' {
            if index + 1 >= bytes.len() {
                return None;
            }
            match bytes[index + 1] {
                b'%' => {}
                b's' => count += 1,
                _ => return None,
            }
            index += 2;
            continue;
        }
        index += 1;
    }
    Some(count)
}

fn plan_pwd(words: &[&str]) -> StageAdmission {
    if words.len() > 2 || (words.len() == 2 && words[1] != "-P") {
        return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    }
    StageAdmission::Direct(DirectStage {
        executable: "/bin/pwd",
        argv: vec!["/bin/pwd".to_owned(), "-P".to_owned()],
        environment_profile: EnvironmentProfile::BasicReadOnly,
    })
}

fn plan_ls(words: &[&str], target_os: SupportedOs) -> StageAdmission {
    let policy = ls_policy(target_os);
    let mut argv = vec![policy.executable.to_owned()];
    argv.extend(policy.forced_argv.iter().map(|arg| (*arg).to_owned()));

    let mut operands: Vec<&str> = Vec::new();
    let mut parsing_options = true;
    let mut explicit_separator = false;
    for word in &words[1..] {
        if parsing_options && *word == "--" {
            parsing_options = false;
            explicit_separator = true;
            continue;
        }
        if parsing_options && word.len() > 1 && word.starts_with('-') {
            for flag in word.bytes().skip(1) {
                let canonical = match flag {
                    b'1' => "-1",
                    b'a' => "-a",
                    b'A' => "-A",
                    b'd' => "-d",
                    b'F' => "-F",
                    b'l' | b'n' => "-n",
                    b'p' => "-p",
                    b'h' => "-h",
                    b't' => "-t",
                    b'r' => "-r",
                    b'S' => "-S",
                    _ => {
                        return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
                    }
                };
                argv.push(canonical.to_owned());
            }
            continue;
        }
        parsing_options = false;
        if !explicit_separator && word.len() > 1 && word.starts_with('-') {
            return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
        }
        operands.push(word);
    }

    if operands.len() > MAX_LS_OPERANDS {
        return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    }
    argv.push("--".to_owned());
    argv.extend(operands.iter().map(|operand| (*operand).to_owned()));
    StageAdmission::Direct(DirectStage {
        executable: policy.executable,
        argv,
        environment_profile: EnvironmentProfile::BasicReadOnly,
    })
}

const fn ls_policy(target_os: SupportedOs) -> LsPolicy {
    match target_os {
        SupportedOs::MacOs | SupportedOs::Linux => LsPolicy {
            executable: "/bin/ls",
            forced_argv: &["-q"],
            symlink_semantics: LsSymlinkSemantics::PlatformDefault,
        },
    }
}

fn plan_wc(words: &[&str]) -> StageAdmission {
    let mut argv = vec!["/usr/bin/wc".to_owned()];
    for word in &words[1..] {
        if word.len() < 2 || !word.starts_with('-') {
            return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
        }
        for flag in word.bytes().skip(1) {
            let canonical = match flag {
                b'L' => "-L",
                b'c' => "-c",
                b'l' => "-l",
                b'm' => "-m",
                b'w' => "-w",
                _ => {
                    return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
                }
            };
            argv.push(canonical.to_owned());
        }
    }
    StageAdmission::Direct(DirectStage {
        executable: "/usr/bin/wc",
        argv,
        environment_profile: EnvironmentProfile::BasicReadOnly,
    })
}

fn plan_cat(words: &[&str]) -> StageAdmission {
    if words.len() != 1 {
        return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    }
    StageAdmission::Direct(DirectStage {
        executable: "/bin/cat",
        argv: vec!["/bin/cat".to_owned()],
        environment_profile: EnvironmentProfile::BasicReadOnly,
    })
}

fn plan_head_or_tail(words: &[&str], executable: &'static str) -> StageAdmission {
    let mut index = 1usize;
    let mut count = "10";
    // `head -40` is `head -n 40`, the form agents write most.
    if let Some(digits) = words.get(index).and_then(|word| word.strip_prefix('-'))
        && digits.starts_with(|c: char| c.is_ascii_digit())
    {
        if !bounded_decimal(digits, MAX_LINE_COUNT) {
            return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
        }
        count = digits;
        index += 1;
    } else if index < words.len() && words[index] == "-n" {
        if index + 1 >= words.len() || !bounded_decimal(words[index + 1], MAX_LINE_COUNT) {
            return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
        }
        count = words[index + 1];
        index += 2;
    }

    if index != words.len() {
        return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    }

    StageAdmission::Direct(DirectStage {
        executable,
        argv: vec![executable.to_owned(), "-n".to_owned(), count.to_owned()],
        environment_profile: EnvironmentProfile::BasicReadOnly,
    })
}

fn plan_grep(words: &[&str]) -> StageAdmission {
    let mut argv = vec!["/usr/bin/grep".to_owned()];

    let mut index = 1usize;
    while index < words.len() {
        let word = words[index];
        if word == "--" {
            index += 1;
            break;
        }
        if word.len() <= 1 || !word.starts_with('-') {
            break;
        }
        for flag in word.bytes().skip(1) {
            let canonical = match flag {
                b'E' => "-E",
                b'F' => "-F",
                b'i' => "-i",
                b'n' => "-n",
                b'v' => "-v",
                _ => {
                    return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
                }
            };
            argv.push(canonical.to_owned());
        }
        index += 1;
    }
    if index >= words.len() || words.len() - index != 1 {
        return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    }
    argv.push("--".to_owned());
    argv.push(words[index].to_owned());
    StageAdmission::Direct(DirectStage {
        executable: "/usr/bin/grep",
        argv,
        environment_profile: EnvironmentProfile::BasicReadOnly,
    })
}

fn plan_git(words: &[&str]) -> StageAdmission {
    if words.len() < 2 {
        return StageAdmission::ApprovalRequired(ApprovalReason::CommandOwnedInput);
    }
    match words[1] {
        "status" => plan_git_status(&words[2..]),
        "diff" => plan_git_diff(&words[2..]),
        "log" => plan_git_log(&words[2..]),
        _ => StageAdmission::ApprovalRequired(ApprovalReason::CommandOwnedInput),
    }
}

fn append_git_prelude(argv: &mut Vec<String>, subcommand: GitSubcommand) {
    argv.push("/usr/bin/git".to_owned());
    argv.extend(
        REPOSITORY_PROGRAMS_OFF
            .iter()
            .chain(DIRECT_GIT_TRANSPORTS_OFF)
            .chain(subcommand.hardened())
            .map(|argument| (*argument).to_owned()),
    );
}

fn direct_git(argv: Vec<String>) -> StageAdmission {
    StageAdmission::Direct(DirectStage {
        executable: "/usr/bin/git",
        argv,
        environment_profile: EnvironmentProfile::GitReadOnly,
    })
}

fn plan_git_status(arguments: &[&str]) -> StageAdmission {
    let mut argv = Vec::new();
    append_git_prelude(&mut argv, GitSubcommand::Status);
    for argument in arguments {
        let canonical = match *argument {
            "-s" => "--short",
            "-b" => "--branch",
            "--short"
            | "--branch"
            | "--porcelain"
            | "--porcelain=v1"
            | "--untracked-files=no"
            | "--untracked-files=normal"
            | "--untracked-files=all" => argument,
            _ => return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument),
        };
        argv.push(canonical.to_owned());
    }
    direct_git(argv)
}

fn plan_git_diff(arguments: &[&str]) -> StageAdmission {
    let mut argv = Vec::new();
    append_git_prelude(&mut argv, GitSubcommand::Diff);
    argv.push("--color=never".to_owned());

    let mut index = 0usize;
    while index < arguments.len() && arguments[index] != "--" {
        let argument = arguments[index];
        if !matches!(
            argument,
            "--cached"
                | "--staged"
                | "--stat"
                | "--shortstat"
                | "--numstat"
                | "--name-only"
                | "--name-status"
                | "--check"
                | "--no-renames"
        ) {
            return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
        }
        argv.push(argument.to_owned());
        index += 1;
    }
    let operands: &[&str] = if index < arguments.len() {
        &arguments[index + 1..]
    } else {
        &[]
    };
    if operands.len() > MAX_GIT_PATHSPECS {
        return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    }
    argv.push("--".to_owned());
    argv.extend(operands.iter().map(|operand| (*operand).to_owned()));
    direct_git(argv)
}

fn plan_git_log(arguments: &[&str]) -> StageAdmission {
    let mut argv = Vec::new();
    append_git_prelude(&mut argv, GitSubcommand::Log);
    argv.push("--color=never".to_owned());
    argv.push("--max-count=100".to_owned());

    let mut index = 0usize;
    while index < arguments.len() && arguments[index] != "--" {
        let argument = arguments[index];
        if argument == "-n" {
            if index + 1 >= arguments.len() || !bounded_decimal(arguments[index + 1], MAX_GIT_LOG_COUNT) {
                return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
            }
            argv.push(arguments[index].to_owned());
            argv.push(arguments[index + 1].to_owned());
            index += 2;
            continue;
        }
        if let Some(count) = argument.strip_prefix("--max-count=") {
            if !bounded_decimal(count, MAX_GIT_LOG_COUNT) {
                return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
            }
            argv.push(argument.to_owned());
            index += 1;
            continue;
        }
        if !matches!(
            argument,
            "--oneline"
                | "--stat"
                | "--shortstat"
                | "--name-only"
                | "--name-status"
                | "--no-merges"
                | "--decorate"
                | "--decorate=short"
                | "--decorate=no"
        ) {
            return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
        }
        argv.push(argument.to_owned());
        index += 1;
    }
    let operands: &[&str] = if index < arguments.len() {
        &arguments[index + 1..]
    } else {
        &[]
    };
    if operands.len() > MAX_GIT_PATHSPECS {
        return StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    }
    argv.push("--".to_owned());
    argv.extend(operands.iter().map(|operand| (*operand).to_owned()));
    direct_git(argv)
}

fn bounded_decimal(value: &str, maximum: usize) -> bool {
    if value.is_empty() {
        return false;
    }
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    value.parse::<usize>().is_ok_and(|parsed| parsed <= maximum)
}

fn is_filesystem_mutation(command: &str) -> bool {
    matches!(
        command,
        "touch" | "rm" | "mkdir" | "rmdir" | "mv" | "cp" | "install" | "chmod" | "chown" | "ln"
    )
}

fn is_network_command(command: &str) -> bool {
    matches!(command, "curl" | "wget" | "ssh" | "scp" | "nc")
}

fn is_process_or_system_command(command: &str) -> bool {
    matches!(
        command,
        "sh" | "bash" | "zsh" | "dash" | "env" | "xargs" | "sudo" | "doas" | "kill" | "pkill" | "nohup"
    )
}

#[cfg(test)]
mod tests;
