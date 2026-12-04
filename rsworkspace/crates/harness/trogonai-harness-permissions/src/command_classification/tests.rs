use super::*;

#[test]
fn assignment_values_with_quotes_or_escapes_stay_one_word() {
    for command in ["CI='x ls' rm -rf .", "CI=\"x ls\" rm -rf .", "CI=x\\ ls rm -rf ."] {
        assert_eq!(base_command_token(command), Some("rm"), "{command}");
        assert_eq!(analysis_command_tail(command), "rm -rf .", "{command}");
    }
    assert_eq!(analysis_command_tail("env CI=x\\ ls rm -rf ."), "rm -rf .");
    assert_eq!(base_command_token("CI=\\ ["), None);
    assert_eq!(base_command_token("CI='x ls rm"), None);
    assert_eq!(analysis_command_tail("CI='x ls rm"), "CI='x ls rm");
}

#[test]
fn word_end_reads_quotes_and_escapes_as_the_shell_does() {
    assert_eq!(word_end("CI='x y' z", 0), Some(8));
    assert_eq!(word_end("CI=\"x y\" z", 0), Some(8));
    assert_eq!(word_end("CI=x\\ y z", 0), Some(7));
    assert_eq!(word_end("CI=1", 0), Some(4));
    assert_eq!(word_end("CI='x", 0), None);
    assert_eq!(word_end("CI=x\\", 0), None);
}

#[test]
fn word_end_reads_substitutions_as_the_shell_does() {
    assert_eq!(word_end("X=$(date +%s) rm", 0), Some(13));
    assert_eq!(word_end("X=${A:-a b} rm", 0), Some(11));
    assert_eq!(word_end("X=`date +%s` rm", 0), Some(12));
    assert_eq!(word_end("X=\"$(echo \"a b\")\" rm", 0), Some(17));
    assert_eq!(word_end("X=$((1 + 2)) rm", 0), Some(12));
    assert_eq!(word_end("X=$(echo ')') rm", 0), Some(13));
    assert_eq!(word_end("X=$(echo `a b`) rm", 0), Some(15));
    assert_eq!(word_end("X=$'a\\' b' rm", 0), Some(10));
    assert_eq!(word_end("X=\"'a\" b'", 0), Some(6));
    for command in ["X=$(echo a", "X=`a b", "X=${a b", "X=\"$(\"", "X=$'a\\' b"] {
        assert_eq!(word_end(command, 0), None, "{command}");
    }
}

#[test]
fn nesting_past_the_cap_is_unclosed() {
    let deep = format!("X={}a{}", "$(".repeat(40), ")".repeat(40));
    assert_eq!(word_end(&deep, 0), None);
}

#[test]
fn substitutions_in_assignment_values_stay_one_word() {
    for command in [
        "CI=$(echo x ls) rm -rf .",
        "CI=${X:-x ls} rm -rf .",
        "CI=`echo x ls` rm -rf .",
    ] {
        assert_eq!(base_command_token(command), Some("rm"), "{command}");
        assert_eq!(analysis_command_tail(command), "rm -rf .", "{command}");
    }
}

#[test]
fn a_command_that_decides_what_it_runs_cannot_be_named_by_its_first_word() {
    for hidden in [
        "bash", "sh", "cmd", "pwsh", "env", "nice", "xargs", "sudo", "doas", "su",
    ] {
        assert!(
            command_requires_literal_pattern(hidden),
            "{hidden} should require a literal pattern"
        );
    }
    assert!(!command_requires_literal_pattern("grep"));
}

#[test]
fn a_bare_command_is_its_own_analysis_tail() {
    assert_eq!(analysis_command_tail("grep foo bar.txt"), "grep foo bar.txt");
}

#[test]
fn analysis_starts_at_the_first_word_that_is_not_a_wrapper() {
    assert_eq!(analysis_command_tail("nice grep foo"), "grep foo");
}

#[test]
fn a_known_environment_assignment_is_transparent() {
    assert_eq!(base_command_token("NODE_ENV=prod grep foo"), Some("grep"));
    assert_eq!(analysis_command_tail("NODE_ENV=prod grep foo"), "grep foo");
}

#[test]
fn an_unknown_environment_assignment_fails_closed() {
    assert_eq!(base_command_token("MY_SECRET=x grep foo"), None);
    assert_eq!(analysis_command_tail("MY_SECRET=x grep foo"), "MY_SECRET=x grep foo");
}

#[test]
fn a_shell_is_never_the_command_it_was_asked_about() {
    assert_eq!(base_command_token("bash -c 'echo hi'"), None);
    assert_eq!(analysis_command_tail("bash -c 'echo hi'"), "bash -c 'echo hi'");
}

#[test]
fn a_timeout_prefix_takes_its_duration_with_it() {
    assert_eq!(analysis_command_tail("timeout 5 grep foo bar"), "grep foo bar");
    assert_eq!(analysis_command_tail("timeout 1.5s grep foo"), "grep foo");
}

#[test]
fn a_timeout_prefix_without_a_duration_is_not_peeled() {
    assert_eq!(analysis_command_tail("timeout grep foo"), "timeout grep foo");
    assert_eq!(analysis_command_tail("timeout 5x grep foo"), "timeout 5x grep foo");
    assert_eq!(analysis_command_tail("timeout"), "timeout");
}

#[test]
fn a_priority_prefix_takes_its_level_with_it() {
    assert_eq!(analysis_command_tail("nice -n 10 grep foo"), "grep foo");
    assert_eq!(analysis_command_tail("nice -10 grep foo"), "grep foo");
    assert_eq!(analysis_command_tail("nice -x grep foo"), "-x grep foo");
}

#[test]
fn a_buffering_prefix_takes_all_of_its_options_with_it() {
    assert_eq!(analysis_command_tail("stdbuf -oL -eL grep foo"), "grep foo");
}

#[test]
fn a_wrapper_with_nothing_after_it_peels_away_to_nothing() {
    assert_eq!(analysis_command_tail("stdbuf"), "");
    assert_eq!(analysis_command_tail("nice"), "");
    assert_eq!(analysis_command_tail("nohup  "), "  ");
}

#[test]
fn a_passthrough_prefix_is_peeled_on_its_own() {
    assert_eq!(analysis_command_tail("nohup grep foo"), "grep foo");
    assert_eq!(analysis_command_tail("time unbuffer grep foo"), "grep foo");
}

#[test]
fn env_is_transparent_only_when_it_carries_a_known_assignment() {
    assert_eq!(analysis_command_tail("env NODE_ENV=prod grep foo"), "grep foo");
    assert_eq!(analysis_command_tail("env -i grep foo"), "env -i grep foo");
    assert_eq!(
        analysis_command_tail("env MY_SECRET=x grep foo"),
        "env MY_SECRET=x grep foo"
    );
    assert_eq!(analysis_command_tail("env grep foo"), "env grep foo");
    assert_eq!(analysis_command_tail("env"), "env");
}

#[test]
fn a_command_whose_arguments_arrive_on_stdin_stays_anchored() {
    assert_eq!(analysis_command_tail("xargs grep foo"), "xargs grep foo");
}

#[test]
fn a_privilege_prefix_stays_anchored() {
    assert_eq!(analysis_command_tail("sudo rm -rf /"), "sudo rm -rf /");
    assert_eq!(analysis_command_tail("doas rm -rf /"), "doas rm -rf /");
    assert_eq!(analysis_command_tail("su -c 'rm -rf /'"), "su -c 'rm -rf /'");
}

#[test]
fn an_ordinary_identifier_is_the_base_command() {
    assert_eq!(base_command_token("python3 file.py"), Some("python3"));
    assert_eq!(base_command_token("git-lfs pull"), Some("git-lfs"));
}

#[test]
fn a_token_that_is_not_a_plain_identifier_is_not_a_base_command() {
    assert_eq!(base_command_token("-rf /tmp"), None);
    assert_eq!(base_command_token("./script"), None);
    assert_eq!(base_command_token("123"), None);
    assert_eq!(base_command_token("foo.bar"), None);
    assert_eq!(base_command_token("GREP foo"), None);
    assert_eq!(base_command_token("git--lfs pull"), None);
    assert_eq!(base_command_token("git- pull"), None);
}

#[test]
fn the_bracket_alias_is_the_one_symbolic_base_command() {
    assert_eq!(base_command_token("[ -f foo ]"), Some("["));
    assert_eq!(base_command_token("] -f foo"), None);
}

#[test]
fn nothing_but_whitespace_names_nothing_and_is_peeled_to_nothing() {
    assert_eq!(base_command_token(" \t "), None);
    assert_eq!(analysis_command_tail(" \t "), " \t ");
    assert_eq!(analysis_command_tail(""), "");
}

#[test]
fn more_than_one_line_is_more_than_one_command() {
    assert_eq!(base_command_token("grep foo\nrm bar"), None);
    assert_eq!(analysis_command_tail("grep foo\nrm bar"), "grep foo\nrm bar");
}

#[test]
fn a_command_with_no_operators_is_its_own_terminal_segment() {
    assert_eq!(terminal_exit_segment("grep foo bar.txt"), Some("grep foo bar.txt"));
}

#[test]
fn the_last_segment_of_a_pipeline_is_the_one_that_decided() {
    assert_eq!(terminal_exit_segment("diff a b | grep changed"), Some("grep changed"));
    assert_eq!(
        terminal_exit_segment("ls -la; grep foo bar.txt"),
        Some("grep foo bar.txt")
    );
    assert_eq!(
        terminal_exit_segment("ls -la\ngrep foo bar.txt"),
        Some("grep foo bar.txt")
    );
    assert_eq!(terminal_exit_segment("printf a | grep b; grep c"), Some("grep c"));
}

#[test]
fn a_conditional_or_background_operator_leaves_no_segment_to_name() {
    assert_eq!(terminal_exit_segment("grep foo bar && echo done"), None);
    assert_eq!(terminal_exit_segment("grep foo bar || echo done"), None);
    assert_eq!(terminal_exit_segment("true & grep foo bar"), None);
}

#[test]
fn a_quoted_operator_is_not_an_operator() {
    assert_eq!(terminal_exit_segment("grep 'foo|bar' baz"), Some("grep 'foo|bar' baz"));
    assert_eq!(terminal_exit_segment("grep \"a && b\" c"), Some("grep \"a && b\" c"));
    assert_eq!(terminal_exit_segment("grep foo\\|bar"), Some("grep foo\\|bar"));
}

#[test]
fn a_quote_nobody_closed_leaves_no_segment_to_name() {
    assert_eq!(terminal_exit_segment("grep 'foo bar"), None);
    assert_eq!(terminal_exit_segment("   "), None);
    assert_eq!(terminal_exit_segment("ls |   "), None);
}

#[test]
fn a_token_reports_where_it_sat() {
    let token = next_token("  grep foo", 0).expect("a token");
    assert_eq!(token.text, "grep");
    assert_eq!(token.start, 2);
    assert_eq!(token.end, 6);
    assert_eq!(next_token("  ", 0), None);
}

#[test]
fn an_assignment_is_a_name_and_a_value() {
    assert!(is_env_assignment("NODE_ENV=prod"));
    assert!(is_env_assignment("_X1=y"));
    assert!(!is_env_assignment("=prod"));
    assert!(!is_env_assignment("node_env=prod"));
    assert!(!is_env_assignment("NODE-ENV=prod"));
    assert!(!is_env_assignment("grep"));
}
