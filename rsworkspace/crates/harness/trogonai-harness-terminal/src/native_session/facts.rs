//! Folding what an actor's authorization grants into the facts a session
//! reports about itself.

use crate::result::SessionFacts;
use crate::store::proof::Authorization;

/// What a session reports about itself, with `next_actions` narrowed to what
/// `authorization`'s actor may actually ask for right now.
pub(crate) fn projected_facts(facts: SessionFacts, authorization: &Authorization) -> SessionFacts {
    let mut projected = facts;
    projected.next_actions =
        authorization
            .controls
            .projected(projected.lifecycle, authorization.actor, projected.attention);
    projected
}

#[cfg(test)]
mod tests;
