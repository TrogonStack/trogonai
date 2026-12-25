use trogonai_harness_contracts::CommandEnding;

use super::{SCRIPT_COMMAND_OUTPUT_BYTES, command_not_started, command_run};
use crate::command_contract::CommandResult;

fn ended(change: impl FnOnce(&mut CommandResult)) -> CommandResult {
    let mut result = CommandResult::new("make", "/w");
    change(&mut result);
    result
}

#[test]
fn every_way_a_run_is_recorded_as_ending_has_one_ending() {
    for (result, ending) in [
        (ended(|run| run.exit_code = Some(0)), CommandEnding::Exited(0)),
        (ended(|run| run.exit_code = Some(3)), CommandEnding::Exited(3)),
        (ended(|run| run.signal = Some(9)), CommandEnding::Exited(137)),
        (ended(|run| run.timed_out = true), CommandEnding::TimedOut),
        (
            ended(|run| run.termination_indeterminate = true),
            CommandEnding::Unknown,
        ),
        (ended(|_| {}), CommandEnding::Unknown),
    ] {
        assert_eq!(command_run(&result, b"", None).ending, ending, "{result:?}");
    }
}

#[test]
fn a_program_reads_the_output_without_colors_or_secrets() {
    let run = command_run(
        &ended(|run| run.exit_code = Some(0)),
        b"\x1b[31mred\x1b[0m\nAPI_TOKEN=sk-live-0123456789abcdef0123456789\n",
        Some("API_TOKEN=sk-live-0123456789abcdef0123456789".to_owned()),
    );
    assert!(run.output.starts_with("red\n"), "{}", run.output);
    assert!(!run.output.contains("0123456789abcdef"), "{}", run.output);
    assert!(!run.problem.expect("a reason").contains("0123456789abcdef"));
    assert!(!run.truncated, "nothing the command said is missing");
    let failed = command_not_started("no shell; API_TOKEN=sk-live-0123456789abcdef0123456789");
    assert!(!failed.problem.expect("a reason").contains("0123456789abcdef"));
}

#[test]
fn output_past_the_bound_keeps_both_ends_and_says_so() {
    let printed = format!("first\n{}\nlast\n", "x".repeat(2 * SCRIPT_COMMAND_OUTPUT_BYTES));
    let run = command_run(&ended(|run| run.exit_code = Some(0)), printed.as_bytes(), None);
    assert!(run.truncated);
    assert!(run.output.len() <= SCRIPT_COMMAND_OUTPUT_BYTES);
    assert!(run.output.starts_with("first\n") && run.output.ends_with("last\n"));
    assert!(run.output.contains("bytes truncated"));

    for result in [
        ended(|run| {
            run.exit_code = Some(0);
            run.truncated = true;
        }),
        ended(|run| {
            run.exit_code = Some(0);
            run.output_incomplete = true;
        }),
    ] {
        assert!(command_run(&result, b"short", None).truncated, "{result:?}");
    }
}
