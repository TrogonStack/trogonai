//! The classifier and the argv oracle have different shell syntax boundaries.

use trogonai_harness_fuzz::command_classification::{
    base_command_is_the_first_word_after_the_assignments, results_stay_inside_the_command,
};
use trogonai_harness_permissions::command_classification::{analysis_command_tail, base_command_token};
use trogonai_harness_permissions::command_lex::unsafe_compound_indicator;

#[test]
fn backquoted_assignment_values_keep_the_outer_command() {
    let command = "TERM=`printf x` ls";
    assert_eq!(base_command_token(command), Some("ls"));
    assert_eq!(analysis_command_tail(command), "ls");
    assert!(unsafe_compound_indicator(command));
    results_stay_inside_the_command(command);
    base_command_is_the_first_word_after_the_assignments(command);
}

#[test]
fn literal_backticks_in_assignments_still_use_the_argv_comparison() {
    for command in ["TERM='`a b`' ls", r"TERM=\`a\` ls"] {
        assert!(!unsafe_compound_indicator(command));
        assert_eq!(base_command_token(command), Some("ls"));
        results_stay_inside_the_command(command);
        base_command_is_the_first_word_after_the_assignments(command);
    }
}
