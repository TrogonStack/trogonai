//! Command classifier properties: results stay inside the command, and the
//! base command is the first word the lexer finds after the environment
//! assignments of a simple command.

use arbitrary::Arbitrary;
use trogonai_harness_permissions::command_classification::{
    analysis_command_tail, base_command_token, is_env_assignment, terminal_exit_segment,
};
use trogonai_harness_permissions::command_lex::{tokenize_argv, unsafe_compound_indicator};

use crate::command_text::{Fragment, command, is_within};

const FRAGMENTS: &[&str] = &[
    " ", "\t", "\n", "ls", "rm", "grep", "git", "find", "-rf", "x", "[", "CI=", "CI=1", "TERM=", "FOO=", "env", "nice",
    "-n", "5", "-5", "time", "stdbuf", "-oL", "timeout", "10s", "sudo", "bash", "nohup", "'", "\"", "\\", "\\ ", "|",
    "&&", "&", ";", ">", "=", "-", "\u{e9}",
];

const SHELL_WHITESPACE: &[char] = &[' ', '\t', '\r', '\n'];

#[derive(Debug, Clone, Arbitrary)]
pub struct Input {
    fragments: Vec<Fragment>,
}

/// What the classifier hands back is a part of the command, never something
/// built from it.
pub fn results_stay_inside_the_command(input: &str) {
    let tail = analysis_command_tail(input);
    assert!(is_within(input, tail));
    assert!(input.ends_with(tail));
    if let Some(segment) = terminal_exit_segment(input) {
        assert!(is_within(input, segment) && !segment.is_empty());
        assert_eq!(segment.trim_matches(SHELL_WHITESPACE), segment);
    }
}

/// The base command agrees with argv tokenization after environment assignments
/// only for literal simple commands. Substitutions need a shell parser; their
/// result slices are still checked by `results_stay_inside_the_command`.
pub fn base_command_is_the_first_word_after_the_assignments(input: &str) {
    let Some(base) = base_command_token(input) else {
        return;
    };
    assert!(is_within(input, base));
    assert!(!base.contains(SHELL_WHITESPACE));
    if unsafe_compound_indicator(input) {
        return;
    }
    let Ok(tokens) = tokenize_argv(input) else {
        return;
    };
    let is_operator = |raw: &str| raw.chars().all(|c| "&|;<>(){}".contains(c));
    if tokens.iter().any(|token| !token.quoted && is_operator(token.raw)) {
        return;
    }
    let first = tokens
        .iter()
        .find(|token| !is_env_assignment(&token.value))
        .expect("every word the shell reads is an assignment, so no command runs");
    assert_eq!(first.value, base);
}

pub fn check(input: &Input) {
    let command = command(&input.fragments, FRAGMENTS, 17, 4);
    results_stay_inside_the_command(&command);
    base_command_is_the_first_word_after_the_assignments(&command);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_assignment_values_do_not_hide_the_command() {
        for command in ["CI='x ls' rm -rf x", "FOO=\"a b\" git status", "CI=1 TERM=x ls"] {
            results_stay_inside_the_command(command);
            base_command_is_the_first_word_after_the_assignments(command);
        }
    }

    #[test]
    fn wrapped_and_compound_commands_stay_inside_the_command() {
        for command in ["sudo env nice -n 5 ls | grep x", "timeout 10s a; b", "a && b &", ""] {
            results_stay_inside_the_command(command);
            base_command_is_the_first_word_after_the_assignments(command);
        }
    }

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("command_classification", check);
    }
}
