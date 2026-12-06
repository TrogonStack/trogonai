//! Facts admission can prove about a call before asking a reviewer.

use trogonai_harness_permissions::classification::{Action, ProvenBindings};
use trogonai_harness_permissions::command_lex;

use crate::current_branch;

/// What a review may treat as already settled about the call.
///
/// # Errors
///
/// Returns [`std::io::Error`] only when branch lookup fails with out-of-memory;
/// here branch lookup is infallible aside from absence.
pub async fn proven_bindings_for_action(
    action: &Action<'_>,
    files: &dyn trogonai_harness_host::FileSystem,
) -> ProvenBindings {
    let Action::Command(command) = action else {
        return ProvenBindings::default();
    };
    let Some(expected) = direct_git_push_branch(command.command) else {
        return ProvenBindings::default();
    };
    let Some(branch) = current_branch::read_current_branch(files, std::path::Path::new(command.resolved_cwd)).await
    else {
        return ProvenBindings::default();
    };
    if expected == branch {
        ProvenBindings {
            current_branch: Some(branch),
        }
    } else {
        ProvenBindings::default()
    }
}

/// Extracts the branch operand from a direct `git push` command.
#[must_use]
pub fn direct_git_push_branch(command: &str) -> Option<String> {
    if command_lex::unsafe_compound_indicator(command) {
        return None;
    }
    let argv = command_lex::tokenize_argv(command).ok()?;
    if argv.len() < 4 || argv[0].value != "git" || argv[1].value != "push" {
        return None;
    }
    for token in &argv {
        if !token.quoted
            && (command_lex::redirection_kind(&token.value).is_some()
                || matches!(token.value.as_str(), "|" | "||" | "&&" | ";" | "&"))
        {
            return None;
        }
    }
    let branch = argv.last()?;
    if branch.value.is_empty()
        || branch.value.starts_with('-')
        || branch.value == "HEAD"
        || !literal_shell_token(branch.raw)
    {
        return None;
    }
    Some(branch.value.clone())
}

/// Whether a shell token is literal rather than expanded.
#[must_use]
pub fn literal_shell_token(raw: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for byte in raw.bytes() {
        if escaped {
            escaped = false;
            continue;
        }
        if byte == b'\\' && !in_single {
            escaped = true;
            continue;
        }
        if byte == b'\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if byte == b'"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if in_single {
            continue;
        }
        if byte == b'$' || byte == b'`' {
            return false;
        }
        if !in_double && matches!(byte, b'*' | b'?' | b'[' | b'~') {
            return false;
        }
    }
    !escaped && !in_single && !in_double
}

#[cfg(test)]
mod tests;
