use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_permissions::{PermissionRuleSet, SessionGrants, SessionPermissions};
use trogonai_harness_subagent::authority::{HostAuthority, HostAuthorityInput, ResolveError};
use trogonai_harness_types::{SessionId, ToolName};

use super::turn_fixture::{RunningTurn, checkpoint};

/// The smallest authority a host could be holding.
///
/// None of what it carries is what these tests are about; that the walk
/// reaches a host at all is.
fn an_authority() -> HostAuthority {
    HostAuthority::capture(HostAuthorityInput {
        tools: vec![ToolName::new("read_file").expect("the test names a tool")],
        integrations: Vec::new(),
        rules: PermissionRuleSet::new(Vec::new()),
        grants: SessionGrants::new(),
        permission_state: SessionPermissions::new(),
        mcp_view: None,
    })
}

#[test]
fn a_checkpoint_set_through_the_fixture_reaches_the_session_under_it() {
    let mut fixture = RunningTurn::new();
    assert!(fixture.stored_checkpoint().is_none());

    fixture.advance(Duration::from_millis(300));
    fixture.with_turn(|turn| {
        block_on(turn.set_recovery_checkpoint(checkpoint())).expect("a checkpoint the session takes");
    });

    assert_eq!(fixture.stored_checkpoint(), Some(checkpoint()));
}

#[test]
fn an_authority_given_to_the_fixture_is_one_its_turn_can_reach() {
    let mut fixture = RunningTurn::new().with_live_authority(an_authority(), PermissionMode::Ask);

    let resolved = fixture.with_turn(|turn| block_on(turn.resolve_live_authority()));

    let snapshot = resolved.expect("a turn the fixture attached to a child");
    assert_eq!(
        snapshot.root_id(),
        &SessionId::new("parent").expect("the fixture names a root")
    );
}

#[test]
fn a_fixture_nobody_gave_an_authority_hands_out_a_turn_that_refuses() {
    let mut fixture = RunningTurn::new();

    let resolved = fixture.with_turn(|turn| block_on(turn.resolve_live_authority()));

    assert_eq!(resolved, Err(ResolveError::HostAuthorityUnavailable));
}
