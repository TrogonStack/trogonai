//! The reference policy.
//!
//! A proposal is approved only when it is a contract a reviewer would accept
//! without reading it closely:
//!
//! - every check runs a program from a short list of build and test tools, so
//!   a draft cannot make its own acceptance a script that always succeeds;
//! - it protects at least one path, so the checks' inputs cannot be rewritten
//!   to pass;
//! - it allows at most a handful of completion claims.

use crate::constants::{ALLOWED_PROGRAMS, MAX_ATTEMPTS};

/// What the policy reads from a draft.
#[derive(Debug, Clone, Copy)]
pub struct Draft<'a> {
    /// The program each check runs, in order.
    pub programs: &'a [&'a str],
    /// How many patterns the draft protects.
    pub protected: usize,
    /// How many completion claims it allows.
    pub max_attempts: u8,
}

/// Approves `draft`, or says why not.
///
/// # Errors
///
/// Returns the reason, in words the model can act on, when the draft does not
/// meet the policy.
pub fn review(draft: &Draft<'_>) -> Result<(), String> {
    if let Some(program) = draft
        .programs
        .iter()
        .find(|program| !ALLOWED_PROGRAMS.contains(program))
    {
        return Err(format!(
            "check program `{program}` is not one of the approved build and test tools ({})",
            ALLOWED_PROGRAMS.join(", ")
        ));
    }
    if draft.protected == 0 {
        return Err("the contract protects no files; protect the tests or inputs its checks read".to_owned());
    }
    if draft.max_attempts > MAX_ATTEMPTS {
        return Err(format!(
            "the contract allows {} completion claims; at most {MAX_ATTEMPTS} are approved",
            draft.max_attempts
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
