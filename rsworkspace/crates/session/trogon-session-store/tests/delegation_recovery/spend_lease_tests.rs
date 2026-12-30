use super::*;
use trogon_session_store::{ReadyPlanAdmission, ReadyPlanAuthority, SessionError};

struct PairAdmission {
    sender: FixtureAdmission,
    recipient: FixtureAdmission,
    revoke_plan: bool,
}

impl SessionAdmission for PairAdmission {
    type Error = FixturePolicyError;
    type Lease = FixtureLease;

    async fn authorize_source(
        &self,
        principal: &SubjectPrincipal,
        session: &SessionKey,
    ) -> Result<Self::Lease, Self::Error> {
        assert_eq!(principal, &caller());
        match session.session_id() {
            "sender" => self.sender.authorize_source(principal, session).await,
            "recipient" => self.recipient.authorize_source(principal, session).await,
            _ => Err(FixturePolicyError),
        }
    }

    async fn authorize_create(&self, _: CreateAdmission<'_>) -> Result<Self::Lease, Self::Error> {
        Err(FixturePolicyError)
    }

    async fn authorize_dispatch(&self, _: DispatchAdmission<'_>) -> Result<Self::Lease, Self::Error> {
        Err(FixturePolicyError)
    }

    async fn authorize_child(&self, _: ChildAdmission<'_>) -> Result<Self::Lease, Self::Error> {
        Err(FixturePolicyError)
    }
}

impl ReadyPlanAuthority for PairAdmission {
    type PlanIdentity = String;

    async fn authorize_ready_plan(
        &self,
        material: ReadyPlanAdmission<'_>,
    ) -> Result<(Self::PlanIdentity, Self::Lease), Self::Error> {
        assert_eq!(material.caller, &caller());
        match material.key.session_id() {
            "sender" => self.sender.authorize_ready_plan(material).await,
            "recipient" => {
                let lease = if self.revoke_plan {
                    &self.sender.plan_withdrawn
                } else {
                    &self.sender.withdrawn
                };
                lease.send_replace(true);
                // An earlier withdrawal must interrupt a blocked second admission.
                std::future::pending().await
            }
            _ => Err(FixturePolicyError),
        }
    }
}

#[tokio::test]
async fn inspect_spend_pair_cancels_recipient_admission_when_either_sender_lease_is_withdrawn() {
    let harness = Harness::new().await;
    let sender = started("sender", b"sender plan");
    let recipient = started("recipient", b"recipient plan");
    let sender_key = key("sender");
    let recipient_key = key("recipient");
    harness.seed_session(&sender_key, &sender).await;
    harness.seed_session(&recipient_key, &recipient).await;
    let principal = caller();
    for revoke_plan in [false, true] {
        let admission = PairAdmission {
            sender: FixtureAdmission::default(),
            recipient: FixtureAdmission::default(),
            revoke_plan,
        };
        let runtime = SessionRuntime::new(
            Arc::clone(&harness.store),
            Arc::new(admission),
            Arc::clone(&harness.codec),
        );
        let read = runtime.inspect_spend_pair(
            &principal,
            (&sender_key, sender.execution_plan.plan_digest.as_option().unwrap()),
            &runtime,
            (
                &recipient_key,
                recipient.execution_plan.plan_digest.as_option().unwrap(),
            ),
        );
        let result = tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .expect("withdrawal should cancel the pending read before its own deadline");
        assert!(matches!(result, Err(SessionError::AuthorityWithdrawn)));
    }
}
