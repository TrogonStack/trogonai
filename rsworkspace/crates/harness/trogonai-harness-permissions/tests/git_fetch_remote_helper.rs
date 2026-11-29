//! Auto mode must send git fetches that run a remote helper to review.

use trogonai_harness_permissions::command_effect::{Admission, TargetOs, known_reversible_auto_command, plan};

const HELPER_FETCHES: &[&str] = &[
    "git fetch probe::x",
    "git fetch -- probe::x",
    "git fetch probe://host/r",
    "git fetch ftp://h/r",
];

#[test]
fn helper_fetches_are_not_auto_allowed() {
    for command in HELPER_FETCHES {
        assert!(
            !known_reversible_auto_command(command, false),
            "{command:?} must require review"
        );
        assert!(
            matches!(
                plan(command, "/workspace", false, TargetOs::Linux),
                Admission::ApprovalRequired(_)
            ),
            "{command:?} must not be direct"
        );
    }
}

#[test]
fn builtin_transport_fetches_stay_auto_allowed() {
    for command in ["git fetch origin", "git fetch https://example.com/repository"] {
        assert!(
            known_reversible_auto_command(command, false),
            "{command:?} should be reversible"
        );
    }
}
