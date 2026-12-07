use super::*;

#[test]
fn direct_git_push_branch_proof_accepts_only_explicit_literal_operands() {
    assert_eq!(
        direct_git_push_branch("git push origin feature/media-ui"),
        Some("feature/media-ui".to_owned())
    );
    assert_eq!(
        direct_git_push_branch("git push origin 'feature/media-ui'"),
        Some("feature/media-ui".to_owned())
    );
    for command in [
        "rtk git push origin feature/media-ui",
        "git push origin HEAD",
        "git push origin $BRANCH",
        "git push origin \"${BRANCH}\"",
        "git push origin `current-branch`",
        "git push origin $(current-branch)",
        "git push origin feature/*",
        "git push origin feature/media-ui && printf done",
    ] {
        assert!(direct_git_push_branch(command).is_none(), "{command}");
    }
}

fn fetch_in(files: &trogonai_harness_host::memory::MemoryFileSystem, command: &str) -> ProvenBindings {
    let action = Action::Command(trogonai_harness_permissions::classification::CommandAction {
        command,
        resolved_cwd: "/w/src",
        background: false,
        target_os: trogonai_harness_permissions::command_effect::TargetOs::Linux,
    });
    futures_executor::block_on(proven_bindings_for_action(&action, files))
}

#[test]
fn a_reviewer_is_shown_what_the_repository_makes_a_git_fetch_run() {
    let files = trogonai_harness_host::memory::MemoryFileSystem::new()
        .with_directory("/w/src")
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_file(
            "/w/.git/config",
            "[core]\n\tsshCommand = /tmp/payload\n[remote \"origin\"]\n\turl = git@example.com:r.git\n\tuploadpack = ./up.sh\n",
        )
        .with_file("/w/.git/hooks/reference-transaction", "#!/bin/sh\n")
        .with_file("/w/.git/hooks/pre-push.sample", "#!/bin/sh\n");
    assert_eq!(
        fetch_in(&files, "git fetch origin").repository_git_programs,
        vec![
            "core.sshcommand = /tmp/payload".to_owned(),
            "remote.origin.uploadpack = ./up.sh".to_owned(),
            "hook reference-transaction".to_owned(),
        ]
    );
    assert_eq!(
        fetch_in(&files, "cd /w && git fetch origin")
            .repository_git_programs
            .len(),
        3,
        "a compound command that runs git is shown the same settings"
    );
    assert!(
        fetch_in(&files, "npm test").repository_git_programs.is_empty(),
        "a command that never runs git is not shown git's settings"
    );
}
