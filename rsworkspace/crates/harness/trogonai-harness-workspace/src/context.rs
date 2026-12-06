//! Runtime context the model reads about workspace reach.

use std::fmt::Write as _;

use trogonai_harness_text::ModelScalar;
use trogonai_harness_types::Message;

use crate::access::AccessScope;

mod constants;
use constants::WRITE_CANNOT_FAIL;

/// The directories this run may reach outside the workspace.
///
/// The note says these directories contribute no project instructions, which is
/// the part a model gets wrong on its own: a reachable repository looks exactly
/// like one whose `AGENTS.md` applies.
pub fn append_workspace_access_context(scope: Option<&AccessScope>, messages: &mut Vec<Message>) {
    let Some(scope) = scope else {
        return;
    };
    let additional = scope.additional();
    if additional.is_empty() {
        return;
    }

    let mut note = String::from(
        "Runtime context: the following additional directories are access-authorized for this run. Relative paths still resolve from the primary workspace. These directories do not contribute AGENTS.md or other project instructions.\n",
    );
    for root in additional {
        let path = root.as_path().to_string_lossy();
        writeln!(note, "- {}", ModelScalar::encode(&path)).expect(WRITE_CANNOT_FAIL);
    }
    messages.push(Message::system(note));
}

#[cfg(test)]
mod tests;
