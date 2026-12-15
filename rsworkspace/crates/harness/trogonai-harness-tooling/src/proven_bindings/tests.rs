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

fn two_repositories() -> trogonai_harness_host::memory::MemoryFileSystem {
    trogonai_harness_host::memory::MemoryFileSystem::new()
        .with_directory("/w/src")
        .with_directory("/b")
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_file("/w/.git/config", "[core]\n\tsshCommand = /w-ssh\n")
        .with_file("/b/.git/HEAD", "ref: refs/heads/main\n")
        .with_file("/b/.git/config", "[core]\n\tsshCommand = /b-ssh\n")
}

#[test]
fn the_repository_shown_is_the_one_git_runs_in() {
    let files = two_repositories();
    for command in [
        "git -C /b fetch origin",
        "git --no-pager -C /b fetch origin",
        "git -C / -C b fetch origin",
        "cd /b && git fetch origin",
        "git -C/b fetch origin",
        "git -C/ -Cb fetch origin",
        "sh -c 'git -C /b fetch origin'",
        "bash -lc \"cd /b && git fetch\"",
    ] {
        let bindings = fetch_in(&files, command);
        assert_eq!(
            bindings.repository_git_programs,
            vec!["core.sshcommand = /b-ssh".to_owned()],
            "{command}"
        );
        assert!(!bindings.repository_git_programs_incomplete, "{command}");
    }
    assert_eq!(
        fetch_in(&files, "git fetch && git -C /b fetch").repository_git_programs,
        vec![
            "/w/src: core.sshcommand = /w-ssh".to_owned(),
            "/b: core.sshcommand = /b-ssh".to_owned(),
        ]
    );
}

#[test]
fn a_repository_the_command_names_only_by_expansion_leaves_the_list_incomplete() {
    let files = two_repositories();
    for command in [
        "git -C \"$REPO\" fetch",
        "cd ~/b && git fetch",
        "cd && git fetch",
        "GIT_DIR=/b/.git git fetch",
        "git -C\"$REPO\" fetch",
        "git --git-dir=/b/.git fetch",
    ] {
        assert!(
            fetch_in(&files, command).repository_git_programs_incomplete,
            "{command}"
        );
    }
    let nested = |depth: usize| {
        (0..depth).fold("git fetch".to_owned(), |script, _| {
            format!("sh -c '{}'", script.replace('\'', "'\\''"))
        })
    };
    assert!(!fetch_in(&files, &nested(MAX_NESTED_SCRIPTS)).repository_git_programs_incomplete);
    assert!(fetch_in(&files, &nested(MAX_NESTED_SCRIPTS + 1)).repository_git_programs_incomplete);
    assert!(!fetch_in(&files, "git fetch origin").repository_git_programs_incomplete);
    assert!(!fetch_in(&files, "npm test").repository_git_programs_incomplete);
}

#[test]
fn a_command_named_only_by_an_expansion_leaves_the_list_incomplete() {
    let files = two_repositories();
    for command in [
        "GIT=git; \"$GIT\" fetch origin",
        "$GIT fetch",
        "GIT=git \"$GIT\" fetch",
        "npm test && ${GIT:-git} fetch",
        "echo hi\n$GIT fetch",
        "`which git` fetch",
        "$(command -v git) fetch",
        "sudo \"$GIT\" fetch",
        "env -i \"$GIT\" fetch",
        "eval \"$CMD\"",
        "~/bin/g fetch",
    ] {
        assert!(
            fetch_in(&files, command).repository_git_programs_incomplete,
            "{command}"
        );
    }
    for command in [
        "npm test \"$ARGS\"",
        "FOO=$BAR npm test",
        "\"npm\" test",
        "echo \"$HOME\" && npm test",
        "git fetch \"$REMOTE\"",
    ] {
        assert!(
            !fetch_in(&files, command).repository_git_programs_incomplete,
            "an expansion that names no command leaves no doubt: {command}"
        );
    }
}

#[test]
fn an_expansion_after_a_keyword_a_redirection_or_a_prefix_option_still_names_a_command() {
    let files = two_repositories();
    for command in [
        "sudo -u root \"$GIT\" fetch",
        "nice -n 5 $GIT fetch",
        "GIT=git; cd /b; nice -n 5 \"$GIT\" fetch origin",
        "env -u HOME \"$GIT\" fetch",
        "GIT=git; cd /b; env -i -u HOME \"$GIT\" fetch origin",
        "> /tmp/log \"$GIT\" fetch",
        "2>/dev/null \"$GIT\" fetch",
        "{ \"$GIT\" fetch; }",
        "( $GIT fetch )",
        "if true; then \"$GIT\" fetch; fi",
        "for r in a; do $GIT fetch; done",
        "while false; do :; done; until true; do \"$GIT\" fetch; done",
        "if \"$GIT\" fetch; then :; fi",
    ] {
        assert!(
            fetch_in(&files, command).repository_git_programs_incomplete,
            "{command}"
        );
    }
    for command in [
        "npm test > \"$LOG\"",
        "sudo -u root npm test",
        "if true; then npm test \"$A\"; fi",
    ] {
        assert!(
            !fetch_in(&files, command).repository_git_programs_incomplete,
            "an expansion that names no command leaves no doubt: {command}"
        );
    }
}

#[test]
fn a_script_handed_to_eval_or_a_shell_is_read_as_a_command() {
    let files = two_repositories();
    for command in [
        "eval '\"$G\" fetch'",
        "eval \\\"\\$G\\\" fetch",
        "sh -c '\"$G\" fetch'",
        "bash -lc '$G fetch'",
        "/bin/sh -c 'cd /b && \"$G\" fetch'",
        "sh -c \"$SCRIPT\"",
        "CMD='git fetch origin'; cd /b; sh -c \"$CMD\"",
        "cd /b; sh -c \"echo $CMD\"",
        "cd /b; eval echo \"$CMD\"",
        "\"sh\" -c '\"$G\" fetch'",
        "'eval' '\"$G\" fetch'",
        "bash --norc -c '$G fetch'",
        "bash -o pipefail -c '$G fetch'",
        "sh 2>/dev/null -c '$G fetch'",
        "sh -c'$G fetch'",
        "sh -c 'echo hi'\n\"$G\" fetch",
        "eval echo hi\n\"$G\" fetch",
    ] {
        assert!(
            fetch_in(&files, command).repository_git_programs_incomplete,
            "{command}"
        );
    }
    for command in ["eval 'npm test'", "sh -c 'npm test \"$A\"'"] {
        assert!(
            !fetch_in(&files, command).repository_git_programs_incomplete,
            "a script that names its commands leaves no doubt: {command}"
        );
    }
    for command in ["sh -c 'echo hi'\ngit -C /b fetch", "eval echo hi\ngit -C /b fetch"] {
        assert!(
            git_targets(command, Path::new("/w"))
                .dirs
                .contains(&PathBuf::from("/b")),
            "the command after the script's line is still read: {command}"
        );
    }
}

#[test]
fn a_directory_change_git_may_not_run_after_leaves_the_list_incomplete() {
    let files = two_repositories();
    for command in [
        "cd /b | git fetch",
        "cd /b || git fetch",
        "cd /b & git fetch",
        "cd /b; git fetch",
        "cd /b\ngit fetch",
        "(cd /b) && git fetch",
        "{ cd /b; } && git fetch",
        "! cd /b && git fetch",
        "true || cd /b && git fetch",
        "cd /b && git fetch; git status",
        "pushd /b && popd && git fetch",
        "cd /b 2>/dev/null && git fetch",
        "cd > /b && git fetch",
    ] {
        assert!(
            fetch_in(&files, command).repository_git_programs_incomplete,
            "{command}"
        );
    }
    for command in ["cd /b; npm test", "cd \"$DIR\" || npm test", "cd ../b | npm test"] {
        assert!(
            !fetch_in(&files, command).repository_git_programs_incomplete,
            "a directory change no git runs after is no doubt about git: {command}"
        );
    }
    let chained = fetch_in(&files, "cd /b && git fetch && git status");
    assert!(!chained.repository_git_programs_incomplete);
    assert_eq!(
        chained.repository_git_programs,
        vec!["core.sshcommand = /b-ssh".to_owned()]
    );
}

#[test]
fn a_link_on_the_way_leads_to_the_repository_it_points_into() {
    let files = two_repositories()
        .with_directory("/b/sub")
        .with_link("/w/link", "/b/sub");
    for command in ["git -C /w/link fetch", "cd /w/link && git fetch"] {
        let bindings = fetch_in(&files, command);
        assert_eq!(
            bindings.repository_git_programs,
            vec!["core.sshcommand = /b-ssh".to_owned()],
            "{command}"
        );
        assert!(!bindings.repository_git_programs_incomplete, "{command}");
    }
    for command in [
        "git -C /w/link/.. fetch",
        "git -C.. fetch",
        "git -C / -C w/.. fetch",
        "set -P && cd /w/link/.. && git fetch",
        "cd ../../b && git fetch",
    ] {
        assert!(
            fetch_in(&files, command).repository_git_programs_incomplete,
            "a `..` taken after a link leads where the link points, so {command} is a guess"
        );
    }
}

#[test]
fn a_directory_that_cannot_be_resolved_leaves_the_list_incomplete() {
    let files = two_repositories().with_link("/w/loop", "/w/loop");
    let bindings = fetch_in(&files, "git -C /w/loop fetch");
    assert!(bindings.repository_git_programs_incomplete);
}

#[test]
fn a_scan_that_left_something_out_leaves_the_list_incomplete() {
    let files = two_repositories().with_file("/w/.git/config", "#".repeat(70 * 1024));
    assert!(fetch_in(&files, "git fetch origin").repository_git_programs_incomplete);
}
