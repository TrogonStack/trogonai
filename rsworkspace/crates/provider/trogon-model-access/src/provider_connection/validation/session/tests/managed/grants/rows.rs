//! One grant lifecycle for every reviewed row: admission, renewal, withdrawal, key custody and disconnect.

use trogon_session_plan::ManagedPlanAdmission;

use super::{
    super::super::history::{Codec, Store},
    *,
};

type Grant = PrimaryGrant<
    Store,
    ManagedPlanAdmission<plan::Owners>,
    Codec,
    JetStreamReadyEvidenceReader,
    ApprovedLaunch,
    ApprovalLease,
>;

/// The session, route and custody that every step of the scenario shares.
struct Scenario<'a> {
    session: &'a ManagedSession,
    routes: &'a Arc<Routes>,
    custody: &'a SessionCustody,
    row: ProviderWire,
}

pub(super) async fn check(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    policy: &Policy,
    model_owner: &watch::Sender<bool>,
    custody: &SessionCustody,
    disconnect: impl Future<Output = ()>,
) {
    let scenario = Scenario {
        session,
        routes,
        custody,
        row: ProviderWire::for_driver(&policy.driver),
    };
    scenario.check_admission(policy).await;
    scenario.check_renewal(policy).await;
    scenario.check_withdrawal(policy, model_owner).await;
    // Nothing so far may have asked custody for the key.
    custody.assert_only_validation();
    harness::check_backend(session, routes, policy, custody).await;
    key_custody::check(session, routes, policy, custody).await;
    scenario.check_disconnect(policy, disconnect).await;
}

impl Scenario<'_> {
    async fn try_issue(&self, policy: &Policy) -> Result<Grant, GrantError> {
        self.routes
            .issue_primary(
                &self.session.history.runtime,
                &self.session.history.caller,
                &self.session.history.key,
                "attempt",
                &self.session.digest,
                policy,
            )
            .await
    }

    async fn issue(&self, policy: &Policy) -> Grant {
        self.try_issue(policy).await.unwrap()
    }

    async fn prove(&self, grant: &Grant, policy: &Policy, request: &PrimaryInvocation<'_>) -> PrimaryProof {
        self.session
            .supervisor
            .prove_primary(grant.ticket(), policy.audience(), request)
            .await
            .unwrap()
    }

    async fn sign_and_admit(&self, grant: &Grant, policy: &Policy, id: Uuid, body: &[u8]) -> Result<(), GrantError> {
        let request = PrimaryInvocation { id, body };
        let proof = self.prove(grant, policy, &request).await;
        grant.admit(&request, &proof).await
    }

    async fn check_admission(&self, policy: &Policy) {
        let row = self.row;
        let mut other_model = policy.clone();
        other_model.model = "unreviewed-model".into();
        assert!(matches!(self.try_issue(&other_model).await, Err(GrantError::Denied)));
        let others = || {
            provider_wire::REVIEWED
                .into_iter()
                .chain([Endpoint::OpenAi])
                .filter(move |other| *other != row.0)
                .map(ProviderWire)
        };
        for other in others() {
            let mut other_driver = policy.clone();
            other_driver.driver.driver_id = Some(plan::driver_name(other.protocol()).into());
            assert!(matches!(self.try_issue(&other_driver).await, Err(GrantError::Denied)));
        }

        let grant = self.issue(policy).await;
        let id = grant.primary_invocation_id("same-grant").unwrap();
        // A signature over another row's exact body cannot spend this grant.
        for other in others() {
            assert!(matches!(
                self.sign_and_admit(&grant, policy, id, &other.body("test")).await,
                Err(GrantError::Request)
            ));
        }
        // The finite rows carry the model in the pinned URI, so a body may not name one at all.
        let mut substituted = row.expected("test");
        substituted["model"] = "unreviewed-model".into();
        assert!(matches!(
            self.sign_and_admit(&grant, policy, id, &serde_json::to_vec(&substituted).unwrap())
                .await,
            Err(GrantError::Request)
        ));
        assert!(matches!(
            self.sign_and_admit(&grant, policy, id, &row.body("different")).await,
            Err(GrantError::Denied)
        ));
        assert!(matches!(
            self.sign_and_admit(&grant, policy, Uuid::new_v4(), &row.body("test"))
                .await,
            Err(GrantError::Denied)
        ));
        // None of those refusals consumed the recorded invocation.
        self.sign_and_admit(&grant, policy, id, &row.body("test"))
            .await
            .unwrap();
        assert!(matches!(
            self.sign_and_admit(&grant, policy, id, &row.body("test")).await,
            Err(GrantError::Replay)
        ));
    }

    /// Renewal is a new grant under current authority. It continues the recorded
    /// invocation without reviving the old ticket or paying twice.
    async fn check_renewal(&self, policy: &Policy) {
        let (expiring, expiry) = self.issue_expiring(policy).await;
        let id = expiring.primary_invocation_id("cross-grant").unwrap();
        let body = self.row.body("test");
        let request = PrimaryInvocation { id, body: &body };
        let old_proof = self.prove(&expiring, policy, &request).await;
        tokio::time::sleep_until(expiry.into()).await;
        assert!(matches!(
            expiring.admit(&request, &old_proof).await,
            Err(GrantError::Expired)
        ));

        let renewed = self.issue(policy).await;
        assert_eq!(renewed.primary_invocation_id("cross-grant").unwrap(), id);
        assert!(matches!(
            renewed.admit(&request, &old_proof).await,
            Err(GrantError::Proof)
        ));
        self.sign_and_admit(&renewed, policy, id, &body).await.unwrap();
        let again = self.issue(policy).await;
        assert!(matches!(
            self.sign_and_admit(&again, policy, id, &body).await,
            Err(GrantError::Replay)
        ));
        assert!(matches!(
            expiring.admit(&request, &old_proof).await,
            Err(GrantError::Expired)
        ));
    }

    /// Issue under an approval that lapses soon. A loaded host may outlast a
    /// short approval while issuing, so extend it until one grant is issued.
    async fn issue_expiring(&self, policy: &Policy) -> (Grant, Instant) {
        let mut lapsing = policy.clone();
        let mut lifetime = Duration::from_secs(2);
        loop {
            lapsing.deadline = Instant::now() + lifetime;
            match self.try_issue(&lapsing).await {
                Ok(grant) => return (grant, lapsing.deadline),
                Err(GrantError::Expired | GrantError::Revoked) if lifetime < AUTHORITY_LIFETIME => lifetime *= 2,
                Err(error) => panic!("expiring grant was refused: {error}"),
            }
        }
    }

    async fn check_withdrawal(&self, policy: &Policy, model_owner: &watch::Sender<bool>) {
        let body = self.row.body("test");
        for owner in [model_owner, &self.session.launch_owner] {
            let grant = self.issue(policy).await;
            let id = grant.primary_invocation_id("revoked").unwrap();
            owner.send_replace(false);
            let withdrawn = self.sign_and_admit(&grant, policy, id, &body).await;
            let reissued = self.try_issue(policy).await;
            owner.send_replace(true);
            assert!(matches!(withdrawn, Err(GrantError::Revoked)));
            assert!(matches!(
                reissued,
                Err(GrantError::Revoked | GrantError::Route(SessionRouteError::Attestation))
            ));
            // Approving again does not revive a grant from the withdrawn revision.
            assert!(matches!(
                self.sign_and_admit(&grant, policy, id, &body).await,
                Err(GrantError::Revoked)
            ));
        }

        // Even an immediate model-policy renewal requires a new grant.
        let retired = self.issue(policy).await;
        let id = retired.primary_invocation_id("revoked").unwrap();
        self.session.model_policy.send_replace(false);
        self.session.model_policy.send_replace(true);
        assert!(matches!(
            self.sign_and_admit(&retired, policy, id, &body).await,
            Err(GrantError::Revoked)
        ));

        let revoked = self.issue(policy).await;
        let sibling = self.issue(policy).await;
        let id = sibling.primary_invocation_id("revoked").unwrap();
        revoked.revoke();
        assert!(matches!(
            self.sign_and_admit(&revoked, policy, id, &body).await,
            Err(GrantError::Revoked)
        ));
        // Neither a withdrawn grant nor a revoked one spent the invocation.
        self.sign_and_admit(&sibling, policy, id, &body).await.unwrap();
    }

    async fn check_disconnect(&self, policy: &Policy, disconnect: impl Future<Output = ()>) {
        let grant = self.issue(policy).await;
        let idle = self.issue(policy).await;
        let id = grant.primary_invocation_id("connection-revocation").unwrap();
        let body = self.row.body("test");
        let request = PrimaryInvocation { id, body: &body };
        let proof = self.prove(&grant, policy, &request).await;
        let claims = self.session.js.get_stream(PRIMARY_INVOCATIONS_STREAM).await.unwrap();
        let claimed = claims.get_info().await.unwrap().state.messages;
        let releases = self.custody.audit.releases().len();
        let denials = self.custody.audit.denials().len();
        disconnect.await;
        assert!(matches!(
            grant
                .dispatch_using(&request, &proof, self.custody.client(), async {
                    panic!("a disconnected provider reached preflight")
                })
                .await,
            Err(DispatchError::Admission(GrantError::Route(SessionRouteError::Route)))
        ));
        assert!(matches!(grant.admit(&request, &proof).await, Err(GrantError::Revoked)));
        assert!(matches!(
            self.sign_and_admit(&idle, policy, id, &body).await,
            Err(GrantError::Route(SessionRouteError::Route))
        ));
        assert!(matches!(
            self.try_issue(policy).await,
            Err(GrantError::Route(SessionRouteError::Route))
        ));
        assert_eq!(claims.get_info().await.unwrap().state.messages, claimed);
        assert_eq!(self.custody.audit.releases().len(), releases);
        assert_eq!(self.custody.audit.denials().len(), denials);
    }
}
