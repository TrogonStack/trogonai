use std::sync::atomic::Ordering;

use trogonai_harness_host::memory::FixedClock;

use super::*;
use crate::access_policy::{ServerIdentity, ToolIdentity, View};
use crate::contract::{ConfigScope, ConfigSource, TransportPrecommit};
use crate::operation_control::OperationHaltedError;
use crate::runtime::{LiveViewProvider, ResolvedLiveView, RuntimeError, ScopedAccess};

fn view() -> View {
    View {
        owner_id: "owner".to_owned(),
        parent_id: "parent".to_owned(),
        runtime_generation: 1,
        features_visible: true,
        servers: vec![ServerIdentity {
            authority_id: 0,
            name: "docs".to_owned(),
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            connection_generation: 1,
            catalog_generation: 1,
            auth_generation: 1,
        }],
        tools: vec![ToolIdentity {
            name: "docs__read".to_owned(),
            server_name: "docs".to_owned(),
        }],
    }
}

struct FixedView(ResolvedLiveView);

#[async_trait::async_trait(?Send)]
impl LiveViewProvider for FixedView {
    async fn resolve(&self) -> Result<ResolvedLiveView, RuntimeError> {
        Ok(self.0.clone())
    }
}

fn commitment<'call>(clock: &'call FixedClock, target: Target<'call>, deadline_ms: i64) -> CallCommitment<'call> {
    CallCommitment {
        access: Access::Unrestricted,
        runtime_generation: 1,
        target,
        retiring: None,
        control: OperationControl::until(deadline_ms, None),
        clock,
        invalidated: false,
    }
}

#[test]
fn a_call_inside_its_deadline_is_committed() {
    let clock = FixedClock::new();
    let guard = FeaturePrecommit::new(commitment(&clock, Target::FeatureServer("docs"), 1_000));
    assert_eq!(futures_executor::block_on(PrecommitGuard::acquire(&&guard)), Ok(()));
}

#[test]
fn a_call_that_has_run_out_of_time_is_not_committed() {
    let clock = FixedClock::new();
    let guard = ToolPrecommit::new(commitment(&clock, Target::Tool("docs__read"), 0));
    assert_eq!(
        futures_executor::block_on(PrecommitGuard::acquire(&&guard)),
        Err(PrecommitRefusedError::Halted(OperationHaltedError::TimedOut))
    );
}

#[test]
fn a_call_somebody_gave_up_on_is_not_committed() {
    let clock = FixedClock::new();
    let cancelled = AtomicBool::new(true);
    let guard = FeaturePrecommit::new(CallCommitment {
        control: OperationControl::until(1_000, Some(&cancelled)),
        ..commitment(&clock, Target::FeatureServer("docs"), 1_000)
    });
    assert!(matches!(
        futures_executor::block_on(PrecommitGuard::acquire(&&guard)),
        Err(PrecommitRefusedError::Halted(OperationHaltedError::Cancelled(_)))
    ));
}

#[test]
fn a_retiring_runtime_commits_nothing_more() {
    let clock = FixedClock::new();
    let retiring = AtomicBool::new(true);
    let guard = ToolPrecommit::new(CallCommitment {
        retiring: Some(&retiring),
        ..commitment(&clock, Target::Tool("docs__read"), 1_000)
    });
    assert_eq!(
        futures_executor::block_on(PrecommitGuard::acquire(&&guard)),
        Err(PrecommitRefusedError::Access(AccessError::Cancelled))
    );
}

#[test]
fn a_feature_catalog_that_changed_underneath_the_call_refuses_it() {
    let clock = FixedClock::new();
    let guard = FeaturePrecommit::new(CallCommitment {
        invalidated: true,
        ..commitment(&clock, Target::FeatureServer("docs"), 1_000)
    });
    assert_eq!(
        futures_executor::block_on(PrecommitGuard::acquire(&&guard)),
        Err(PrecommitRefusedError::CatalogChanged(CatalogSubject::Feature))
    );
    assert!(!guard.holds_authority());
}

#[test]
fn a_tool_catalog_that_changed_underneath_the_call_names_the_tool_catalog() {
    let clock = FixedClock::new();
    let guard = ToolPrecommit::new(CallCommitment {
        invalidated: true,
        ..commitment(&clock, Target::Tool("docs__read"), 1_000)
    });
    assert_eq!(
        futures_executor::block_on(PrecommitGuard::acquire(&&guard)),
        Err(PrecommitRefusedError::CatalogChanged(CatalogSubject::Tool))
    );
}

#[test]
fn a_scoped_caller_holds_its_resolved_authority_until_the_guard_is_released() {
    let clock = FixedClock::new();
    let captured = view();
    let provider = FixedView(ResolvedLiveView {
        authority_generation: 5,
        view: view(),
        action_authority_generation: 0,
    });
    let guard = FeaturePrecommit::new(CallCommitment {
        access: Access::Scoped(ScopedAccess {
            captured: &captured,
            admission_authority_generation: 5,
            live: &provider,
            action_authority_generation: 0,
        }),
        ..commitment(&clock, Target::FeatureServer("docs"), 1_000)
    });

    assert_eq!(futures_executor::block_on(PrecommitGuard::acquire(&&guard)), Ok(()));
    assert!(guard.holds_authority());
    PrecommitGuard::release(&&guard);
    assert!(!guard.holds_authority());
}

#[test]
fn a_transport_holds_the_guard_and_releases_it_once() {
    let clock = FixedClock::new();
    let guard = FeaturePrecommit::new(commitment(&clock, Target::FeatureServer("docs"), 1_000));
    let mut hold = TransportPrecommit::new(&guard);

    assert_eq!(futures_executor::block_on(hold.acquire()), Ok(()));
    assert!(hold.is_acquired());
    assert_eq!(futures_executor::block_on(hold.acquire()), Ok(()));
    hold.release();
    assert!(!hold.is_acquired());
    hold.release();
}

#[test]
fn a_call_that_is_refused_leaves_no_authority_behind() {
    let clock = FixedClock::new();
    let captured = view();
    let provider = FixedView(ResolvedLiveView {
        authority_generation: 5,
        view: view(),
        action_authority_generation: 0,
    });
    let retiring = AtomicBool::new(false);
    let guard = ToolPrecommit::new(CallCommitment {
        access: Access::Scoped(ScopedAccess {
            captured: &captured,
            admission_authority_generation: 5,
            live: &provider,
            action_authority_generation: 0,
        }),
        retiring: Some(&retiring),
        invalidated: true,
        ..commitment(&clock, Target::Tool("docs__read"), 1_000)
    });

    assert!(futures_executor::block_on(PrecommitGuard::acquire(&&guard)).is_err());
    assert!(!guard.holds_authority());
    assert!(!retiring.load(Ordering::Acquire));
}
