//! Git fetches that run a remote helper are never planned as direct commands.

use trogonai_harness_permissions::command_effect::{Admission, TargetOs, plan};

const HELPER_FETCHES: &[&str] = &[
    "git fetch probe::x",
    "git fetch -- probe::x",
    "git fetch probe://host/r",
    "git fetch ftp://h/r",
];

#[test]
fn helper_fetches_are_not_direct() {
    for command in HELPER_FETCHES {
        assert!(
            matches!(
                plan(command, "/workspace", false, TargetOs::Linux),
                Admission::ApprovalRequired(_)
            ),
            "{command:?} must not be direct"
        );
    }
}
