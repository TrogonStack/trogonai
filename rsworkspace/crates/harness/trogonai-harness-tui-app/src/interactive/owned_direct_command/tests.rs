use super::*;

fn pinned_path(shell: &ShellSpec) -> &str {
    match shell {
        ShellSpec::Executable { path, .. } => path.as_str(),
        ShellSpec::UserLogin => panic!("expected a pinned shell, got the user's login shell"),
    }
}

#[test]
fn an_unsupported_login_shell_is_pinned_to_the_platform_fallback() {
    let shell = direct_command_shell(Some(Path::new("/bin/sh")), TargetOs::Linux).expect("shell");

    assert_eq!(pinned_path(&shell), "/bin/bash");
}

#[test]
fn a_supported_login_shell_is_pinned_unchanged() {
    let shell = direct_command_shell(Some(Path::new("/usr/bin/zsh")), TargetOs::Linux).expect("shell");

    assert_eq!(pinned_path(&shell), "/usr/bin/zsh");
}

#[test]
fn no_login_shell_leaves_the_choice_to_the_host() {
    let shell = direct_command_shell(None, TargetOs::Linux).expect("shell");

    assert!(matches!(shell, ShellSpec::UserLogin));
}
