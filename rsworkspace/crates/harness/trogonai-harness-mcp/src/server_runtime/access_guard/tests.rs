use super::*;
use crate::access_policy::{ServerIdentity, ToolIdentity, View};
use crate::contract::{ConfigScope, ConfigSource, TransportPrecommit};
use crate::runtime::{LiveViewProvider, RuntimeError, ScopedAccess};
use crate::server_runtime::{catalog::McpServerConfig, server::McpServer};

fn view(runtime_generation: u64, features_visible: bool) -> View {
    View {
        owner_id: "owner".to_owned(),
        parent_id: "parent".to_owned(),
        runtime_generation,
        features_visible,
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

struct RefusingView;

#[async_trait::async_trait(?Send)]
impl LiveViewProvider for RefusingView {
    async fn resolve(&self) -> Result<ResolvedLiveView, RuntimeError> {
        Err(RuntimeError::failed("the authority is unreadable"))
    }
}

fn live(authority_generation: u64, view: View) -> FixedView {
    FixedView(ResolvedLiveView {
        authority_generation,
        view,
        action_authority_generation: 0,
    })
}

#[test]
fn scoped_authority_cannot_retarget_a_new_server_with_identical_epochs() {
    let configured = || {
        let mut server = McpServer::configured(McpServerConfig {
            name: "docs".to_owned(),
            ..Default::default()
        });
        server.connection_generation = 1;
        server.catalog_generation = 1;
        server.auth_generation = 1;
        server
    };
    let previous = configured();
    let replacement = configured();
    let mut captured = view(1, true);
    captured.servers[0].authority_id = previous.authority.id();
    let provider = live(5, captured.clone());
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 5,
        live: &provider,
        action_authority_generation: 0,
    });
    assert_eq!(authorize_owned_server(access, 1, &previous), Ok(()));
    assert_eq!(
        authorize_owned_server(access, 1, &replacement),
        Err(AccessError::AuthorityChanged)
    );
}

#[test]
fn an_unrestricted_caller_has_nothing_to_resolve() {
    assert_eq!(
        futures_executor::block_on(resolve_live_authority(Access::Unrestricted, 1)),
        Ok(None)
    );
}

#[test]
fn a_disabled_caller_is_refused_outright() {
    assert_eq!(
        futures_executor::block_on(resolve_live_authority(Access::Disabled, 1)),
        Err(AccessError::Denied)
    );
}

#[test]
fn a_caller_admitted_against_another_runtime_has_lost_its_authority() {
    let captured = view(1, true);
    let provider = live(5, view(1, true));
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 5,
        live: &provider,
        action_authority_generation: 0,
    });
    assert_eq!(
        futures_executor::block_on(resolve_live_authority(access, 2)),
        Err(AccessError::AuthorityChanged)
    );
}

#[test]
fn a_caller_admitted_under_no_authority_at_all_has_lost_it() {
    let captured = view(1, true);
    let provider = live(5, view(1, true));
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 0,
        live: &provider,
        action_authority_generation: 0,
    });
    assert_eq!(
        futures_executor::block_on(resolve_live_authority(access, 1)),
        Err(AccessError::AuthorityChanged)
    );
}

#[test]
fn a_moved_authority_generation_has_lost_it() {
    let captured = view(1, true);
    let provider = live(6, view(1, true));
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 5,
        live: &provider,
        action_authority_generation: 0,
    });
    assert_eq!(
        futures_executor::block_on(resolve_live_authority(access, 1)),
        Err(AccessError::AuthorityChanged)
    );
}

#[test]
fn an_action_generation_that_moved_has_lost_it() {
    let captured = view(1, true);
    let provider = FixedView(ResolvedLiveView {
        authority_generation: 5,
        view: view(1, true),
        action_authority_generation: 9,
    });
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 5,
        live: &provider,
        action_authority_generation: 8,
    });
    assert_eq!(
        futures_executor::block_on(resolve_live_authority(access, 1)),
        Err(AccessError::AuthorityChanged)
    );
}

#[test]
fn an_unreadable_authority_is_reported_rather_than_assumed() {
    let captured = view(1, true);
    let provider = RefusingView;
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 5,
        live: &provider,
        action_authority_generation: 0,
    });
    assert!(matches!(
        futures_executor::block_on(resolve_live_authority(access, 1)),
        Err(AccessError::Unresolved(_))
    ));
}

#[test]
fn a_scoped_caller_that_still_holds_its_view_reaches_its_server() {
    let captured = view(1, true);
    let provider = live(5, view(1, true));
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 5,
        live: &provider,
        action_authority_generation: 0,
    });
    assert!(
        futures_executor::block_on(authorize_live_access(access, 1, Target::FeatureServer("docs")))
            .expect("the authority still stands")
            .is_some()
    );
}

#[test]
fn a_caller_who_lost_sight_of_features_cannot_reach_them() {
    let captured = view(1, true);
    let provider = live(5, view(1, false));
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 5,
        live: &provider,
        action_authority_generation: 0,
    });
    assert_eq!(
        futures_executor::block_on(authorize_live_access(access, 1, Target::FeatureServer("docs"))),
        Err(AccessError::AuthorityChanged)
    );
}

#[test]
fn an_unrestricted_guard_allows_everything_and_a_disabled_one_nothing() {
    let guard = futures_executor::block_on(OperationAccessGuard::new(Access::Unrestricted, 1))
        .expect("an unrestricted caller resolves");
    assert!(guard.allows(Target::Tool("docs__read")));

    assert_eq!(
        futures_executor::block_on(OperationAccessGuard::new(Access::Disabled, 1)).err(),
        Some(AccessError::Denied)
    );
}

#[test]
fn a_guard_re_reads_the_authority_when_it_is_refreshed() {
    let captured = view(1, true);
    let provider = live(5, view(1, true));
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 5,
        live: &provider,
        action_authority_generation: 0,
    });
    let mut guard = futures_executor::block_on(OperationAccessGuard::new(access, 1)).expect("the authority stands");
    assert!(guard.allows(Target::ToolServer("docs")));
    assert_eq!(
        futures_executor::block_on(guard.refresh_and_authorize(Target::ToolServer("docs"))),
        Ok(())
    );
}

#[test]
fn reauthorizing_takes_its_own_snapshot() {
    assert_eq!(
        futures_executor::block_on(reauthorize_operation(
            Access::Unrestricted,
            1,
            Target::ToolServer("docs")
        )),
        Ok(())
    );
    assert_eq!(
        futures_executor::block_on(reauthorize_operation(Access::Disabled, 1, Target::ToolServer("docs"))),
        Err(AccessError::Denied)
    );
}

#[test]
fn a_precommit_holds_the_authority_only_while_it_is_acquired() {
    let captured = view(1, true);
    let provider = live(5, view(1, true));
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 5,
        live: &provider,
        action_authority_generation: 0,
    });
    let guard = ServerAccessPrecommit::new(access, 1, Target::FeatureServer("docs"), None);
    let mut precommit = TransportPrecommit::new(&guard);

    futures_executor::block_on(precommit.acquire()).expect("the authority stands");
    assert!(guard.holds_authority());
    precommit.release();
    assert!(!guard.holds_authority());
}

#[test]
fn a_retiring_runtime_commits_nothing_more() {
    let retiring = AtomicBool::new(true);
    let guard = ServerAccessPrecommit::new(Access::Unrestricted, 1, Target::FeatureServer("docs"), Some(&retiring));
    let mut precommit = TransportPrecommit::new(&guard);
    assert_eq!(
        futures_executor::block_on(precommit.acquire()),
        Err(AccessError::Cancelled)
    );
    assert!(!guard.holds_authority());
}

#[test]
fn retirement_during_live_resolution_refuses_the_precommit() {
    struct RetiringView<'a> {
        flag: &'a AtomicBool,
        live: ResolvedLiveView,
    }

    #[async_trait::async_trait(?Send)]
    impl LiveViewProvider for RetiringView<'_> {
        async fn resolve(&self) -> Result<ResolvedLiveView, RuntimeError> {
            self.flag.store(true, Ordering::Release);
            Ok(self.live.clone())
        }
    }

    let retiring = AtomicBool::new(false);
    let captured = view(1, true);
    let provider = RetiringView {
        flag: &retiring,
        live: live(5, captured.clone()).0,
    };
    let guard = ServerAccessPrecommit::new(
        Access::Scoped(ScopedAccess {
            captured: &captured,
            admission_authority_generation: 5,
            live: &provider,
            action_authority_generation: 0,
        }),
        1,
        Target::Tool("docs__read"),
        Some(&retiring),
    );
    let mut precommit = TransportPrecommit::new(&guard);

    assert_eq!(
        futures_executor::block_on(precommit.acquire()),
        Err(AccessError::Cancelled)
    );
    assert!(!guard.holds_authority());
}

#[test]
fn a_precommit_that_loses_the_authority_holds_nothing() {
    let captured = view(1, true);
    let provider = live(5, view(1, false));
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 5,
        live: &provider,
        action_authority_generation: 0,
    });
    let guard = ServerAccessPrecommit::new(access, 1, Target::FeatureServer("docs"), None);
    let mut precommit = TransportPrecommit::new(&guard);
    assert_eq!(
        futures_executor::block_on(precommit.acquire()),
        Err(AccessError::AuthorityChanged)
    );
    assert!(!guard.holds_authority());
}
