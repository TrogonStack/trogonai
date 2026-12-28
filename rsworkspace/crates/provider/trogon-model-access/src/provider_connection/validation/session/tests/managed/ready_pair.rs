//! Two independently attested Sessions share a Team and a broker account.

use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::kv;
use trogon_team_nats::TrustedTeamSessionRuntime;
use trogon_team_service::TeamServiceError;

use super::super::{Check, Endpoint, ResolvedModelRoute, TeamBindingError, run_managed_session};
use super::{ManagedSession, Routes, grants, team_membership, team_publication::fixture_runtime};

fn mapping(caller: &str) -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        caller_id: caller.into(),
        native_session_id: format!("native-{caller}"),
        installation_id: format!("installation-{caller}"),
        ..fixture_runtime()
    }
}

#[tokio::test]
async fn ready_pair_withdrawing_one_agent_preserves_the_other_session() {
    Box::pin(run_managed_session(None, Endpoint::OpenAi, Check::ReadyPair)).await;
}

impl ManagedSession {
    pub(in super::super) async fn check_ready_pair(
        &self,
        routes: &Arc<Routes>,
        model: &str,
        route: ResolvedModelRoute,
    ) {
        let js = &self.js;
        let author = self.verify(routes).await.unwrap();
        let (mut reviewer, review_routes) = Self::start_named(
            js,
            &routes.tenant,
            &author.identity().project_id().value,
            route,
            routes.stores.history.clone(),
            ("review-session", "review-agent"),
            None,
        )
        .await;
        let review_routes = Arc::new(review_routes);
        reviewer.mark_ready(&review_routes).await;
        let review = reviewer.verify(&review_routes).await.unwrap();
        assert_ne!(author.identity().plan_digest(), review.identity().plan_digest());
        assert_ne!(author.launch().confirmation_key, review.launch().confirmation_key);
        for name in ["TEAM_SESSIONS", "TEAM_SESSION_ASSIGNMENTS"] {
            js.create_key_value(kv::Config {
                bucket: name.into(),
                history: 5,
                ..Default::default()
            })
            .await
            .unwrap();
        }
        let access = team_membership::paired_team_access(js, author.identity(), review.identity()).await;
        let (_lead_grant, lead_policy) = grants::approve(self, routes, model);
        let (review_grant, review_policy) = grants::approve(&reviewer, &review_routes, model);
        // A primary grant for the other Session cannot authorize this launch.
        assert!(
            review_routes
                .own_team_session(
                    reviewer.history.runtime.clone(),
                    &lead_policy,
                    js,
                    mapping("remy"),
                    u64::MAX
                )
                .await
                .is_err()
        );
        let (lead, review) = tokio::join!(
            routes.own_team_session(
                self.history.runtime.clone(),
                &lead_policy,
                js,
                mapping("quinn"),
                u64::MAX
            ),
            review_routes.own_team_session(
                reviewer.history.runtime.clone(),
                &review_policy,
                js,
                mapping("remy"),
                u64::MAX
            ),
        );
        let lead = lead.unwrap();
        let review = review.unwrap();
        let sender = access.resolve("quinn").await.unwrap();
        let recipient = access.resolve("remy").await.unwrap();
        assert_eq!(sender.team_id, recipient.team_id);
        assert_eq!(sender.agent_id, author.identity().agent_revision().agent_id);
        assert_eq!(sender.session_id, self.history.key.session_id());
        assert_eq!(sender.native_session_id, "native-quinn");
        assert_eq!(recipient.agent_id, "review-agent");
        assert_eq!(recipient.session_id, "review-session");
        assert_eq!(recipient.native_session_id, "native-remy");
        assert_eq!(access.resolve(&recipient.agent_id).await, Err(TeamServiceError::Denied));

        review_grant.send_replace(false);
        let closed = tokio::time::timeout(Duration::from_secs(20), review.wait())
            .await
            .unwrap();
        assert!(matches!(closed, Err(TeamBindingError::Assignment)));
        assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));
        assert_eq!(access.resolve("quinn").await.unwrap(), sender);

        lead.stop().await.unwrap();
        assert_eq!(access.resolve("quinn").await, Err(TeamServiceError::Denied));
    }
}
