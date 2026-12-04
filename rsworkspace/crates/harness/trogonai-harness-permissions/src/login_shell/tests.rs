use super::{CommandShell, LoginShellError, ShellKind, fallback_login_shell, shell_environment, supported_login_shell};
use crate::command_effect::TargetOs;
use std::path::{Path, PathBuf};
use trogonai_harness_contracts::{CommandEnvironment, ShellProfile};

#[test]
fn a_shell_is_recognised_by_its_name_and_not_by_where_it_lives() {
    assert_eq!(ShellKind::of(Path::new("/bin/bash")), Some(ShellKind::Bash));
    assert_eq!(ShellKind::of(Path::new("/opt/homebrew/bin/zsh")), Some(ShellKind::Zsh));
    assert_eq!(ShellKind::of(Path::new("/usr/bin/fish")), None);
    assert_eq!(ShellKind::of(Path::new("/")), None);
}

#[test]
fn an_unsupported_shell_falls_back_to_the_one_the_platform_ships() {
    assert_eq!(
        supported_login_shell(Some(Path::new("/usr/bin/fish")), TargetOs::MacOs),
        Ok(PathBuf::from("/bin/zsh"))
    );
    assert_eq!(
        supported_login_shell(Some(Path::new("/usr/bin/fish")), TargetOs::Linux),
        Ok(PathBuf::from("/bin/bash"))
    );
    assert_eq!(fallback_login_shell(TargetOs::Other), "/bin/bash");
}

#[test]
fn a_supported_shell_is_kept_exactly_as_it_was_configured() {
    assert_eq!(
        supported_login_shell(Some(Path::new("/opt/homebrew/bin/zsh")), TargetOs::MacOs),
        Ok(PathBuf::from("/opt/homebrew/bin/zsh"))
    );
}

#[test]
fn nothing_to_fall_back_from_is_a_failure_rather_than_a_guess() {
    assert_eq!(
        supported_login_shell(None, TargetOs::MacOs),
        Err(LoginShellError::MissingLoginShell)
    );
    assert_eq!(
        supported_login_shell(Some(Path::new("bin/bash")), TargetOs::MacOs),
        Err(LoginShellError::RelativeShellPath)
    );
}

#[test]
fn a_call_that_names_no_profile_asks_for_the_users_own_environment() {
    assert_eq!(
        shell_environment(Some(Path::new("/bin/zsh")), None, TargetOs::MacOs),
        Ok(CommandEnvironment::shell(ShellProfile::User, "/bin/zsh"))
    );
    assert_eq!(
        shell_environment(Some(Path::new("/bin/zsh")), Some(ShellProfile::Clean), TargetOs::MacOs),
        Ok(CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh"))
    );
}

#[test]
fn a_command_shell_reports_the_program_it_will_start_rather_than_the_one_configured() {
    let unsupported = CommandShell::new(Some(PathBuf::from("/usr/bin/fish")), TargetOs::Linux);
    assert_eq!(unsupported.configured(), Some(Path::new("/usr/bin/fish")));
    assert_eq!(unsupported.executable(), Some(PathBuf::from("/bin/bash")));

    let supported = CommandShell::new(Some(PathBuf::from("/bin/zsh")), TargetOs::MacOs);
    assert_eq!(supported.executable(), Some(PathBuf::from("/bin/zsh")));
}

#[test]
fn a_command_shell_with_nothing_usable_configured_reports_no_executable() {
    assert_eq!(CommandShell::new(None, TargetOs::Linux).executable(), None);
    assert_eq!(
        CommandShell::new(Some(PathBuf::from("bin/zsh")), TargetOs::Linux).executable(),
        None
    );
}
