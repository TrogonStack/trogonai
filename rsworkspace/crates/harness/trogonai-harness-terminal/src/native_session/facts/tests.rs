use std::num::NonZeroU64;

use trogonai_harness_types::SessionId;

use super::*;
use crate::attention::{ActorRole, Attention, AttentionState, WriteLease};
use crate::authority::AllowedControls;
use crate::checkpoint::{ScreenRecovery, ScreenUnavailableReason};
use crate::cursor::RawCursor;
use crate::lifecycle::Lifecycle;
use crate::shell::{Backend, PersistenceLevel};

fn facts_with(lifecycle: Lifecycle, attention: AttentionState) -> SessionFacts {
    let cursor = RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 0);
    SessionFacts {
        session_id: SessionId::new("s-projected-facts").expect("a session name"),
        lifecycle,
        attention,
        backend: Backend::Native,
        persistence: PersistenceLevel::Durable,
        output: crate::result::OutputPosition::new(
            cursor,
            None,
            None,
            ScreenRecovery::Unavailable(ScreenUnavailableReason::Missing),
        )
        .expect("a session that has written nothing"),
        model_managed: true,
        timed_out: false,
        next_actions: AllowedControls::full(),
    }
}

#[test]
fn narrows_next_actions_to_what_the_authorized_actor_may_ask_now() {
    let facts = facts_with(Lifecycle::Running, AttentionState::idle());
    let authorization = Authorization {
        actor: ActorRole::Human,
        controls: AllowedControls::full(),
    };
    let projected = projected_facts(facts, &authorization);
    assert_eq!(
        AllowedControls::full().projected(Lifecycle::Running, ActorRole::Human, AttentionState::idle()),
        projected.next_actions
    );
}

#[test]
fn strips_write_when_the_other_side_holds_the_lease() {
    let agent_holds_it =
        AttentionState::new(Attention::AgentWait, WriteLease::Agent).expect("a lease that matches who is waiting");
    let facts = facts_with(Lifecycle::Running, agent_holds_it);
    let authorization = Authorization {
        actor: ActorRole::Human,
        controls: AllowedControls::full(),
    };
    let projected = projected_facts(facts, &authorization);
    assert!(!projected.next_actions.allows(crate::lifecycle::Action::Write));
}
