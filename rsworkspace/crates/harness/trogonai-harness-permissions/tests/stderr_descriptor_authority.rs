//! The stderr exception must agree with the descriptor the shell actually reads.

use trogonai_harness_permissions::command_effect::known_reversible_auto_command;

#[test]
fn escaped_descriptors_do_not_receive_the_stderr_exception() {
    for command in [r"git status \2>&1", "git status\t\\2>&1"] {
        assert!(
            !known_reversible_auto_command(command, false),
            "{command:?} must require review"
        );
    }
}

#[test]
fn separated_or_quoted_descriptors_do_not_receive_the_stderr_exception() {
    for command in [
        "git status 2 >&1",
        "git status 2\t>&1",
        "git status '2'>&1",
        "git status \"2\">&1",
        "git status ''2>&1",
        "git status 2''>&1",
        "git status 02>&1",
        "git status 2>&1 >&2",
    ] {
        assert!(
            !known_reversible_auto_command(command, false),
            "{command:?} must require review"
        );
    }
}

#[test]
fn bare_adjacent_stderr_descriptors_remain_reversible() {
    for command in [
        "git status 2>&1",
        "git status\t2>&1",
        "git status 2>& 1",
        r"git status 2>&\1",
        "git status 2>&1 && git remote -v",
        "npm install 2>&1",
    ] {
        assert!(
            known_reversible_auto_command(command, false),
            "{command:?} should remain reversible"
        );
        assert!(!known_reversible_auto_command(command, true));
    }
}
