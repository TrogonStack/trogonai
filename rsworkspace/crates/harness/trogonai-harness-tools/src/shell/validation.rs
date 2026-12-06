//! Checking one decoded `shell` call before it runs.

use super::arguments::argument_problem;
use super::input::{Action, Input};

/// Every rule about what the model wrote for one call.
///
/// Host-dependent checks for run `cwd` and `profile` remain on the execution slice.
///
/// # Errors
///
/// One sentence naming what the model should fix.
pub fn validate(input: &Input) -> Result<(), String> {
    match input.action {
        Action::Run => validate_run(input),
        Action::Interact => validate_interact(input),
        Action::Stop => Ok(()),
    }
}

fn validate_run(input: &Input) -> Result<(), String> {
    if let Some(problem) = argument_problem(input) {
        return Err(problem.to_owned());
    }
    Ok(())
}

fn validate_interact(input: &Input) -> Result<(), String> {
    if let Some(problem) = argument_problem(input) {
        return Err(problem.to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
