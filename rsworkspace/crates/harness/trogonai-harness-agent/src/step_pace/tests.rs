use trogonai_harness_config::MaxAgentSteps;

use crate::run_clock::RunPhase;
use crate::runtime_config::{StepBudget, StepPacing};

/// The note each step of a turn under `budget` gets, in order.
fn notes(budget: &StepBudget, steps: usize) -> Vec<Option<String>> {
    let mut told = None;
    (0..steps).map(|step| budget.step_guidance(&mut told, step)).collect()
}

#[test]
fn a_turn_without_a_limit_is_told_nothing() {
    let budget = StepBudget::of(MaxAgentSteps::Unbounded);
    assert!(notes(&budget, 50).iter().all(Option::is_none));
}

#[test]
fn a_turn_is_told_its_limit_at_the_start_and_halfway_and_reminded_in_the_last_quarter() {
    let budget = StepBudget::of(MaxAgentSteps::from_count(8));
    let notes = notes(&budget, 8);

    let told: Vec<usize> = (0..8).filter(|step| notes[*step].is_some()).collect();
    assert_eq!(told, vec![0, 4, 6, 7]);
    assert!(notes[0].as_deref().is_some_and(|note| note.contains("8 steps left,")));
    assert!(notes[4].as_deref().is_some_and(|note| note.contains("4 steps left,")));
    assert!(
        notes[6]
            .as_deref()
            .is_some_and(|note| note.starts_with("Steps left in this turn: 2 steps.") && note.contains("Start no new"))
    );
    assert_eq!(
        notes[7].as_deref(),
        Some("Steps left in this turn: 1 step. No new changes: check what you have and leave it working.")
    );
}

#[test]
fn a_wrapping_up_turn_counts_only_the_steps_before_its_report() {
    let budget = StepBudget::of(MaxAgentSteps::from_count(100)).wrapping_up();
    let notes = notes(&budget, 100);

    assert!(notes[0].as_deref().is_some_and(
        |note| note.contains("You have 99 steps") && note.contains("one last step with no tools is your report")
    ));
    assert!(
        notes[75]
            .as_deref()
            .is_some_and(|note| note.starts_with("Steps left before your report: 24 steps."))
    );
    assert_eq!(
        notes[98].as_deref(),
        Some("Steps left before your report: 1 step. No new changes: check what you have.")
    );
}

#[test]
fn a_resumed_turn_is_told_where_it_stands() {
    let budget = StepBudget::of(MaxAgentSteps::from_count(10));
    let mut told = None;

    let note = budget.step_guidance(&mut told, 6);

    assert_eq!(told, Some(RunPhase::Halfway));
    assert!(note.is_some_and(|note| note.contains("4 steps left,")));
}

#[test]
fn a_one_step_wrapping_up_turn_works_its_step_with_tools() {
    let budget = StepBudget::of(MaxAgentSteps::from_count(1)).wrapping_up();

    let note = budget.step_guidance(&mut None, 0);

    assert!(note.is_some_and(|note| note.starts_with("This turn has 1 step left, counting this one;")));
}

#[test]
fn a_silently_paced_turn_is_told_nothing_at_any_step() {
    let budget = StepBudget::of(MaxAgentSteps::from_count(8)).paced(StepPacing::Silent);
    assert!(notes(&budget, 8).iter().all(Option::is_none));

    let wrapping_up = StepBudget::of(MaxAgentSteps::from_count(1))
        .wrapping_up()
        .paced(StepPacing::Silent);
    assert!(notes(&wrapping_up, 1).iter().all(Option::is_none));
}

#[test]
fn a_budget_is_announced_unless_asked_otherwise() {
    assert_eq!(StepBudget::default().pacing, StepPacing::Announced);
    assert_eq!(
        StepBudget::of(MaxAgentSteps::from_count(8)).pacing,
        StepPacing::Announced
    );
}
