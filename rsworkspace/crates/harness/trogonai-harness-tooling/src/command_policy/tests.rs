use super::*;

const DISCARD: &str = "note: command may discard version-control state";
const REMOVAL: &str = "note: command may remove files forcefully";

#[test]
fn quoted_and_escaped_assignment_values_do_not_hide_the_command() {
    for command in [
        "CI='x ls' rm -rf /tmp/x",
        "CI=\"x ls\" rm -rf /tmp/x",
        "CI=x\\ ls rm -rf /tmp/x",
        "env CI=x\\ ls rm -rf /tmp/x",
        "sudo CI='x ls' rm -rf /tmp/x",
    ] {
        assert_eq!(command_risk_note_for(command), Some(REMOVAL), "{command}");
        assert_eq!(
            command_safer_alternative_for(command),
            Some("safer: inspect targets first"),
            "{command}"
        );
    }
    assert_eq!(command_risk_note_for("CI='x ls' git reset --hard"), Some(DISCARD));
    assert_eq!(command_risk_note_for("CI='x ls rm -rf /tmp/x"), None);
}

#[test]
fn substitutions_in_safe_assignment_values_do_not_hide_the_command() {
    for command in [
        "CI=$(echo a b) rm -rf /tmp/x",
        "CI=\"$(echo a b)\" rm -rf /tmp/x",
        "CI=${X:-a b} rm -rf /tmp/x",
        "CI=`echo a b` rm -rf /tmp/x",
        "env CI=$(echo a b) rm -rf /tmp/x",
    ] {
        assert_eq!(command_risk_note_for(command), Some(REMOVAL), "{command}");
        assert_eq!(
            command_safer_alternative_for(command),
            Some("safer: inspect targets first"),
            "{command}"
        );
    }
    assert_eq!(command_risk_note_for("X=$(date +%s) rm -rf /tmp/x"), None);
}

#[test]
fn semantic_annotation_sees_past_substitutions_in_assignment_values() {
    for command in [
        "CI=$(echo a b) grep foo .",
        "CI=\"$(echo a b)\" grep foo .",
        "CI=${X:-a b} grep foo .",
        "CI=`echo a b` grep foo .",
        "env CI=$(echo a b) grep foo .",
    ] {
        assert_eq!(
            semantic_exit_annotation(command, 1, ""),
            Some("note: no matches found"),
            "{command}"
        );
    }
    assert_eq!(semantic_exit_annotation("CI=$(echo a b grep foo .", 1, ""), None);
}

#[test]
fn throwing_version_control_state_away_is_worth_saying() {
    assert_eq!(command_risk_note_for("git reset --hard"), Some(DISCARD));
    assert_eq!(
        command_safer_alternative_for("git reset --hard"),
        Some("safer: inspect git status first and revert only the intended files")
    );
}

#[test]
fn removing_files_with_operands_is_worth_saying() {
    for command in [
        "rm scratch.txt",
        "rmdir generated",
        "unlink stale-link",
        "shred secret.txt",
        "git clean -fd",
        "git rm tracked.txt",
        "/bin/rm scratch.txt",
        "/usr/bin/git clean -fd",
        "git -C nested clean -fd",
        "git --git-dir=.git rm tracked.txt",
    ] {
        assert_eq!(
            destructive_effect_for(command),
            Some(DestructiveEffect::RemoveFiles),
            "{command}"
        );
        assert_eq!(command_risk_note_for(command), Some(REMOVAL), "{command}");
    }
}

#[test]
fn dry_run_and_help_git_shapes_are_not_worth_saying() {
    for command in [
        "git clean --dry-run",
        "git clean -nd",
        "git clean -nfeignored",
        "git -C nested clean --dry-run",
        "git rm --dry-run tracked.txt",
        "git rm -n -- tracked.txt",
        "git rm --help",
        "git clean --help",
        "git clean -h",
        "git clean -hf",
        "git clean -fh",
        "git rm -h tracked.txt",
        "git rm -hf tracked.txt",
        "git reset -h --hard",
        "git reset -hq --hard",
        "git -C clean status",
        "git --unknown clean -fd",
    ] {
        assert_eq!(command_risk_note_for(command), None, "{command}");
    }
}

#[test]
fn exclude_patterns_that_look_like_flags_still_count_as_removal() {
    for command in [
        "git rm -- -n",
        "git clean -f -- -n",
        "git clean -f -e --dry-run",
        "git clean -f --exclude --dry-run",
        "git clean -f -e-n",
        "git clean -fe-n",
        "git clean -f --exclude=--dry-run",
        "git clean -f -ehelp",
        "git clean -f -fehelp",
    ] {
        assert_eq!(
            destructive_effect_for(command),
            Some(DestructiveEffect::RemoveFiles),
            "{command}"
        );
    }
}

#[test]
fn hard_reset_after_operands_is_worth_saying() {
    assert_eq!(
        destructive_effect_for("git reset --hard HEAD~1"),
        Some(DestructiveEffect::DiscardVersionControlState)
    );
}

#[test]
fn targetless_removal_is_not_worth_saying() {
    for command in [
        "rm",
        "rm -f",
        "rm --help",
        "rm --version",
        "rm # no target",
        "rm -- # no target",
        "rmdir --verbose",
        "unlink --help",
        "shred -n 3",
        "git rm # no target",
        "git rm -- # no target",
        "git reset # --hard",
        "rm -f; printf ok",
        "git rm --dry-run; printf ok",
        "rm -f < input.txt",
        "rm victim > output.txt",
        "printf ok # harmless; rm victim",
        "cat <<EOF\nrm victim\nEOF",
    ] {
        assert_eq!(command_risk_note_for(command), None, "{command}");
    }
}

#[test]
fn shell_comments_do_not_hide_later_commands() {
    assert_eq!(destructive_effect_for("rm -- -n"), Some(DestructiveEffect::RemoveFiles));
    assert_eq!(
        destructive_effect_for("git clean -f # --dry-run"),
        Some(DestructiveEffect::RemoveFiles)
    );
    assert_eq!(
        destructive_effect_for("printf ok # ignored; rm first\nrm second"),
        Some(DestructiveEffect::RemoveFiles)
    );
    assert_eq!(
        destructive_effect_for("printf foo\\ #bar; rm victim"),
        Some(DestructiveEffect::RemoveFiles)
    );
    assert_eq!(
        destructive_effect_for("printf foo\\;#bar; rm victim"),
        Some(DestructiveEffect::RemoveFiles)
    );
    assert_eq!(
        destructive_effect_for("printf foo\\\n#bar; rm victim"),
        Some(DestructiveEffect::RemoveFiles)
    );
    assert_eq!(destructive_effect_for("printf \\\n# comment; rm ignored"), None);
    assert_eq!(
        destructive_effect_for("git reset --hard; printf ok"),
        Some(DestructiveEffect::DiscardVersionControlState)
    );
    assert_eq!(
        destructive_effect_for("rm victim; printf ok"),
        Some(DestructiveEffect::RemoveFiles)
    );
}

#[test]
fn shell_inspection_names_the_tool_that_does_it_directly() {
    assert_eq!(
        command_safer_alternative_for("cat src/main.zig"),
        Some("safer: use read_file for file inspection")
    );
    assert_eq!(
        command_safer_alternative_for("ls src"),
        Some("safer: use glob_files for discovery")
    );
    assert_eq!(
        command_safer_alternative_for("rg needle src"),
        Some("safer: use grep_files for exact local search")
    );
    assert_eq!(
        command_safer_alternative_for("find src -name '*.zig'"),
        Some("safer: use glob_files for discovery")
    );
}

#[test]
fn a_command_that_is_more_than_one_command_is_not_offered_an_alternative() {
    assert_eq!(command_safer_alternative_for("cat src/main.zig | wc -l"), None);
    assert_eq!(command_safer_alternative_for("git status"), None);
}

#[test]
fn a_privilege_prefix_does_not_hide_what_it_runs() {
    assert_eq!(command_risk_note_for("sudo rm -rf /tmp"), Some(REMOVAL));
    assert_eq!(command_risk_note_for("doas rm -rf /tmp"), Some(REMOVAL));
    assert_eq!(command_risk_note_for("sudo git reset --hard"), Some(DISCARD));
    assert_eq!(command_risk_note_for("sudo -u root -- rm -rf /tmp"), Some(REMOVAL));
    assert_eq!(command_risk_note_for("sudo NODE_ENV=prod rm -rf /tmp"), Some(REMOVAL));
}

#[test]
fn a_quoted_payload_handed_to_a_shell_is_read_as_the_command_it_is() {
    assert_eq!(command_risk_note_for("su -c 'rm -rf /tmp'"), Some(REMOVAL));
    assert_eq!(command_risk_note_for("su -c \"git reset --hard\""), Some(DISCARD));
    assert_eq!(command_risk_note_for("su root -c 'rm -rf /tmp'"), Some(REMOVAL));
    assert_eq!(command_risk_note_for("su -c rm"), None);
}

#[test]
fn a_payload_whose_quote_never_closes_is_not_read_at_all() {
    assert_eq!(command_risk_note_for("su -c 'rm -rf /tmp"), None);
    assert_eq!(command_risk_note_for("su -c \"git reset --hard"), None);
    assert_eq!(command_risk_note_for("su -c"), None);
}

#[test]
fn a_wrapper_does_not_hide_what_it_runs() {
    assert_eq!(command_risk_note_for("nice rm -rf /tmp"), Some(REMOVAL));
    assert_eq!(command_risk_note_for("timeout 5 git reset --hard"), Some(DISCARD));
    assert_eq!(
        command_risk_note_for("env NODE_ENV=prod git reset --hard"),
        Some(DISCARD)
    );
    assert_eq!(command_risk_note_for("MY_SECRET=x rm -rf /tmp"), Some(REMOVAL));
}

#[test]
fn a_command_written_inside_quotes_is_not_a_command() {
    assert_eq!(command_risk_note_for("echo 'rm -rf /tmp'"), None);
    assert_eq!(command_risk_note_for("git commit -m \"rm -rf /tmp\""), None);
}

#[test]
fn a_command_after_an_operator_is_still_a_command() {
    assert_eq!(command_risk_note_for("echo ok; rm -f scratch"), Some(REMOVAL));
    assert_eq!(command_risk_note_for("echo ok && rm -f scratch"), Some(REMOVAL));
    assert_eq!(command_risk_note_for("echo ok || rm -f scratch"), Some(REMOVAL));
    assert_eq!(command_risk_note_for("echo ok | rm -f scratch"), Some(REMOVAL));
    assert_eq!(command_risk_note_for("echo ok\nrm -f scratch"), Some(REMOVAL));
}

#[test]
fn nothing_matching_is_not_a_failure() {
    assert_eq!(
        semantic_exit_annotation("grep foo bar", 1, ""),
        Some("note: no matches found")
    );
    assert_eq!(semantic_exit_annotation("grep foo bar", 2, ""), None);
    assert_eq!(semantic_exit_annotation("grep foo bar", 0, ""), None);
}

#[test]
fn a_path_that_could_not_be_read_is_not_a_failed_search() {
    assert_eq!(
        semantic_exit_annotation("find /tmp -name foo", 1, "find: /tmp/p: Permission denied"),
        Some("note: some paths could not be read")
    );
    assert_eq!(
        semantic_exit_annotation("find /tmp -name foo", 1, "find: /tmp/p: Operation not permitted"),
        Some("note: some paths could not be read")
    );
}

#[test]
fn a_find_that_was_asked_the_wrong_question_is_a_failure() {
    assert_eq!(
        semantic_exit_annotation("find /tmp -bad", 1, "find: -bad: unknown primary or operator"),
        None
    );
    assert_eq!(
        semantic_exit_annotation("find /tmp -name", 1, "find: -name: requires more arguments"),
        None
    );
}

#[test]
fn a_comparison_and_a_condition_report_their_answer_as_an_exit_code() {
    assert_eq!(
        semantic_exit_annotation("diff a b", 1, ""),
        Some("note: compared files differ")
    );
    assert_eq!(
        semantic_exit_annotation("cmp a b", 1, ""),
        Some("note: compared files differ")
    );
    assert_eq!(
        semantic_exit_annotation("test -f foo", 1, ""),
        Some("note: condition evaluated false")
    );
    assert_eq!(
        semantic_exit_annotation("[ -f foo ]", 1, ""),
        Some("note: condition evaluated false")
    );
}

#[test]
fn the_segment_that_decided_the_exit_code_is_the_one_annotated() {
    for command in [
        "timeout 5 grep foo bar.txt",
        "diff a b | grep changed",
        "ls -la; grep foo bar.txt",
        "ls -la\ngrep foo bar.txt",
        "grep 'foo|bar' baz",
    ] {
        assert_eq!(
            semantic_exit_annotation(command, 1, ""),
            Some("note: no matches found"),
            "{command}"
        );
    }
    assert_eq!(semantic_exit_annotation("grep foo bar | wc -l", 1, ""), None);
}

#[test]
fn an_exit_code_no_single_segment_owns_is_not_annotated() {
    assert_eq!(semantic_exit_annotation("grep foo bar && echo done", 1, ""), None);
    assert_eq!(semantic_exit_annotation("true & grep foo bar", 1, ""), None);
}

#[test]
fn a_command_nobody_recognises_is_not_annotated() {
    assert_eq!(semantic_exit_annotation("python3 myscript.py", 1, ""), None);
    assert_eq!(semantic_exit_annotation("ls -z", 1, ""), None);
    assert_eq!(semantic_exit_annotation("", 1, ""), None);
    assert_eq!(semantic_exit_annotation("grep 'unterminated", 1, ""), None);
}
