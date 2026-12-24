use super::*;

fn segment_texts(command: &str) -> Vec<String> {
    pipe_segments(command)
        .expect("a lexable command")
        .into_iter()
        .map(|segment| segment.text.to_owned())
        .collect()
}

#[test]
fn pipe_segments_splits_unquoted_pipes() {
    assert_eq!(
        segment_texts("printf a | grep a | wc -l"),
        ["printf a", "grep a", "wc -l"]
    );
}

#[test]
fn pipe_segments_ignores_quoted_pipes() {
    assert_eq!(
        segment_texts("printf 'a|b' | grep \"c|d\""),
        ["printf 'a|b'", "grep \"c|d\""]
    );
}

#[test]
fn pipe_segments_ignores_escaped_pipes() {
    let segments = segment_texts("printf a\\|b | cat");
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0], "printf a\\|b");
}

#[test]
fn pipe_segments_does_not_split_logical_or() {
    assert_eq!(segment_texts("grep x file || true"), ["grep x file || true"]);
}

#[test]
fn pipe_segments_keeps_overwrite_pipe_redirection_within_its_segment() {
    assert_eq!(segment_texts("printf x >| out | cat"), ["printf x >| out", "cat"]);
}

#[test]
fn pipe_segments_reports_unbalanced_quotes() {
    assert_eq!(pipe_segments("printf 'x | cat"), Err(LexError::UnbalancedQuote));
}

#[test]
fn pipe_segments_reports_malformed_trailing_escapes() {
    assert_eq!(pipe_segments("printf x\\"), Err(LexError::MalformedEscape));
}

#[test]
fn pipe_segments_rejects_an_embedded_nul() {
    assert_eq!(pipe_segments("cat \0 file"), Err(LexError::EmbeddedNul));
}

#[test]
fn a_segment_reports_where_it_sat_in_the_whole_command() {
    let segments = pipe_segments("  printf a  |  cat  ").expect("a lexable command");
    assert_eq!(segments[0].start, 2);
    assert_eq!(segments[0].end, 10);
    assert_eq!(segments[1].text, "cat");
}

#[test]
fn tokenize_argv_decodes_single_and_double_quoted_tokens() {
    let argv = tokenize_argv("grep 'hello world' \"file name.txt\"").expect("a lexable command");
    assert_eq!(argv.len(), 3);
    assert_eq!(argv[1].value, "hello world");
    assert_eq!(argv[2].value, "file name.txt");
    assert!(argv[1].quoted);
}

#[test]
fn tokenize_argv_preserves_raw_byte_offsets() {
    let argv = tokenize_argv("  cat 'a b'").expect("a lexable command");
    assert_eq!(argv[0].start, 2);
    assert_eq!(argv[0].end, 5);
    assert_eq!(argv[1].raw, "'a b'");
}

#[test]
fn tokenize_argv_handles_escaped_spaces_without_splitting() {
    let argv = tokenize_argv("cat file\\ name.txt").expect("a lexable command");
    assert_eq!(argv.len(), 2);
    assert_eq!(argv[1].value, "file name.txt");
    assert_eq!(argv[1].raw, "file\\ name.txt");
}

#[test]
fn tokenize_argv_emits_redirection_operators_as_tokens() {
    let argv = tokenize_argv("printf ok>out.txt &>> log.txt >&err.txt < in.txt <> state.txt << EOF <<< value <& 0")
        .expect("a lexable command");
    assert_eq!(argv[2].value, ">");
    assert_eq!(argv[4].value, "&>>");
    assert_eq!(argv[6].value, ">&");
    assert_eq!(argv[7].value, "err.txt");
    assert_eq!(argv[8].value, "<");
    assert_eq!(argv[10].value, "<>");
    assert_eq!(argv[12].value, "<<");
    assert_eq!(argv[14].value, "<<<");
    assert_eq!(argv[16].value, "<&");
}

#[test]
fn redirection_kind_classifies_shell_redirects() {
    assert_eq!(redirection_kind("<"), Some(RedirectionKind::ReadPath));
    assert_eq!(redirection_kind("<>"), Some(RedirectionKind::ReadWritePath));
    assert_eq!(redirection_kind(">"), Some(RedirectionKind::WritePath));
    assert_eq!(redirection_kind("&>>"), Some(RedirectionKind::WritePath));
    assert_eq!(redirection_kind("<<"), Some(RedirectionKind::Unsupported));
    assert_eq!(redirection_kind("<<<"), Some(RedirectionKind::Unsupported));
    assert_eq!(redirection_kind("<&"), Some(RedirectionKind::Unsupported));
    assert_eq!(redirection_kind("|"), None);
}

#[test]
fn tokenize_argv_distinguishes_empty_argv_from_tokenization_failure() {
    assert!(tokenize_argv("   \t ").expect("a lexable command").is_empty());
    assert_eq!(tokenize_argv("\"unterminated"), Err(LexError::UnbalancedQuote));
}

#[test]
fn tokenize_argv_reports_malformed_trailing_escapes() {
    assert_eq!(tokenize_argv("printf x\\"), Err(LexError::MalformedEscape));
}

#[test]
fn tokenize_argv_rejects_an_embedded_nul() {
    assert_eq!(tokenize_argv("cat \0 file"), Err(LexError::EmbeddedNul));
}

#[test]
fn an_escaped_multibyte_character_survives_tokenizing_whole() {
    let argv = tokenize_argv("printf \\\u{20ac}x").expect("a lexable command");
    assert_eq!(argv[1].value, "\u{20ac}x");
}

#[test]
fn unsafe_compound_indicator_detects_subshells_and_groups() {
    assert!(unsafe_compound_indicator("echo $(pwd)"));
    assert!(unsafe_compound_indicator("(cd src; make)"));
    assert!(unsafe_compound_indicator("{ echo hi; }"));
    assert!(!unsafe_compound_indicator("grep '(' file"));
}

#[test]
fn unsafe_compound_indicator_detects_logical_control_syntax() {
    assert!(unsafe_compound_indicator("cd src && touch x"));
    assert!(unsafe_compound_indicator("grep x file || true"));
    assert!(unsafe_compound_indicator("sleep 1 &"));
    assert!(!unsafe_compound_indicator("printf a | grep a"));
}

#[test]
fn unsafe_compound_indicator_ignores_escaped_and_quoted_compound_characters() {
    assert!(!unsafe_compound_indicator("printf \\& \\| \\;"));
    assert!(!unsafe_compound_indicator("printf \"$(literal)\""));
}

#[test]
fn unsafe_compound_indicator_refuses_what_it_cannot_lex() {
    assert!(unsafe_compound_indicator("cat \0 file"));
    assert!(unsafe_compound_indicator("printf 'x"));
    assert!(unsafe_compound_indicator("printf x\\"));
}

#[test]
fn wrapper_strip_argv_strips_safe_env_and_process_wrappers() {
    let argv =
        tokenize_argv("env NODE_ENV=prod nice -n 5 timeout --foreground 10s grep x file").expect("a lexable command");
    let stripped = wrapper_strip_argv(&argv).expect("an accountable wrapper chain");
    assert_eq!(stripped[0].value, "grep");
    assert_eq!(stripped[2].value, "file");
}

#[test]
fn wrapper_strip_argv_declines_ambiguous_wrappers() {
    let env_argv = tokenize_argv("env -i grep x").expect("a lexable command");
    assert!(wrapper_strip_argv(&env_argv).is_none());

    let timeout_argv = tokenize_argv("timeout --kill-after '1;rm' 10s grep x").expect("a lexable command");
    assert!(wrapper_strip_argv(&timeout_argv).is_none());
}

#[test]
fn wrapper_strip_argv_leaves_a_bare_command_alone() {
    let argv = tokenize_argv("grep x file").expect("a lexable command");
    let stripped = wrapper_strip_argv(&argv).expect("nothing to strip");
    assert_eq!(stripped.len(), 3);
    assert_eq!(stripped[0].value, "grep");
}

#[test]
fn a_wrapper_with_nothing_left_to_run_is_not_accountable() {
    for command in ["nohup", "time -p", "stdbuf -o0", "env CI=1"] {
        let argv = tokenize_argv(command).expect("a lexable command");
        assert!(
            wrapper_strip_argv(&argv).is_none() || argv.len() == 1,
            "{command} named no program to run"
        );
    }
}
