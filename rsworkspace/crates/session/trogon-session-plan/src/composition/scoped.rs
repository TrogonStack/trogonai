use std::collections::BTreeMap;

use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_store::{SessionAdmissionLease, SessionKey};

use super::SessionSourceAuthority;
use crate::{PlanError, source};

/// Upper bound on independently issued principal grants for one Session.
pub const MAX_SCOPED_SOURCE_GRANTS: usize = 16;

/// [`SessionSourceAuthority`] for one exact Session and principal-specific leases.
///
/// Construction is the trusted deployment decision boundary. Grants must already
/// be independently issued and live. A lease clone must retain the same decision.
#[derive(Clone)]
pub struct ScopedSessionSource<L> {
    key: SessionKey,
    grants: BTreeMap<SubjectPrincipal, L>,
}

impl<L> ScopedSessionSource<L>
where
    L: SessionAdmissionLease + Clone,
{
    /// Bind independently issued live grants to one exact Session key.
    ///
    /// Requires a nonempty, uniquely principal-scoped, bounded grant set whose
    /// decisions are live at construction. Later authorization only matches the
    /// authenticated caller against that retained set.
    pub fn new(key: SessionKey, grants: impl IntoIterator<Item = (SubjectPrincipal, L)>) -> Result<Self, PlanError> {
        let mut map = BTreeMap::new();
        for (principal, lease) in grants {
            if map.len() >= MAX_SCOPED_SOURCE_GRANTS {
                return Err(PlanError::Limit);
            }
            source::live(&lease)?;
            if map.insert(principal, lease).is_some() {
                return Err(PlanError::InvalidPlan);
            }
        }
        if map.is_empty() {
            return Err(PlanError::Limit);
        }
        Ok(Self { key, grants: map })
    }

    pub fn key(&self) -> &SessionKey {
        &self.key
    }
}

impl<L> SessionSourceAuthority for ScopedSessionSource<L>
where
    L: SessionAdmissionLease + Clone,
{
    type Lease = L;

    fn namespace(&self) -> &NatsToken {
        self.key.namespace()
    }

    async fn authorize_source(&self, caller: &SubjectPrincipal, key: &SessionKey) -> Result<Self::Lease, PlanError> {
        if key != &self.key {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let lease = self.grants.get(caller).ok_or(PlanError::OriginalSourceMismatch)?;
        source::live(lease)?;
        Ok(lease.clone())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use std::time::{Duration, Instant};

    use tokio::sync::watch;

    #[derive(Clone)]
    struct Decision {
        live: watch::Receiver<bool>,
        deadline: Instant,
    }

    impl SessionAdmissionLease for Decision {
        type Error = PlanError;

        fn require_live(&self) -> Result<(), Self::Error> {
            if *self.live.borrow() && !self.live.has_changed().unwrap_or(true) && Instant::now() < self.deadline {
                Ok(())
            } else {
                Err(PlanError::AuthorityWithdrawn)
            }
        }

        fn deadline(&self) -> Instant {
            self.deadline
        }

        async fn withdrawn(&self) {
            if self.require_live().is_ok() {
                let mut live = self.live.clone();
                let _ = tokio::time::timeout_at(self.deadline.into(), live.changed()).await;
            }
        }
    }

    fn key(session: &str) -> SessionKey {
        SessionKey::new(NatsToken::new("fixture").unwrap(), session).unwrap()
    }

    fn principal(id: &str) -> SubjectPrincipal {
        SubjectPrincipal::from_tokens("service", id).unwrap()
    }

    fn decision(live: watch::Receiver<bool>) -> Decision {
        Decision {
            live,
            deadline: Instant::now() + Duration::from_secs(30),
        }
    }

    #[tokio::test]
    async fn authorizes_the_matched_principal_for_the_exact_key() {
        let (tx, rx) = watch::channel(true);
        let source = ScopedSessionSource::new(key("parent"), [(principal("executor"), decision(rx))]).unwrap();
        let lease = source
            .authorize_source(&principal("executor"), &key("parent"))
            .await
            .unwrap();
        assert_eq!(lease.require_live(), Ok(()));
        drop(tx);
        assert_eq!(lease.require_live(), Err(PlanError::AuthorityWithdrawn));
    }

    #[tokio::test]
    async fn rejects_a_key_mismatch_and_a_distinct_caller() {
        let (_tx, rx) = watch::channel(true);
        let source = ScopedSessionSource::new(key("parent"), [(principal("executor"), decision(rx))]).unwrap();

        assert_eq!(
            source
                .authorize_source(&principal("executor"), &key("other"))
                .await
                .err(),
            Some(PlanError::OriginalSourceMismatch)
        );
        assert_eq!(
            source
                .authorize_source(&principal("reader"), &key("parent"))
                .await
                .err(),
            Some(PlanError::OriginalSourceMismatch)
        );
    }

    #[test]
    fn construction_rejects_duplicates_empty_sets_and_dead_grants() {
        let (_live, rx) = watch::channel(true);
        assert_eq!(
            ScopedSessionSource::new(
                key("parent"),
                [
                    (principal("executor"), decision(rx.clone())),
                    (principal("executor"), decision(rx)),
                ]
            )
            .err(),
            Some(PlanError::InvalidPlan)
        );
        assert_eq!(
            ScopedSessionSource::new(key("parent"), std::iter::empty::<(SubjectPrincipal, Decision)>()).err(),
            Some(PlanError::Limit)
        );

        let (tx, rx) = watch::channel(true);
        let expired = Decision {
            live: rx.clone(),
            deadline: Instant::now(),
        };
        assert_eq!(
            ScopedSessionSource::new(key("parent"), [(principal("executor"), expired)]).err(),
            Some(PlanError::AuthorityWithdrawn)
        );
        tx.send_replace(false);
        assert_eq!(
            ScopedSessionSource::new(key("parent"), [(principal("executor"), decision(rx))]).err(),
            Some(PlanError::AuthorityWithdrawn)
        );
    }

    #[tokio::test]
    async fn withdrawing_one_grant_does_not_invalidate_or_fallback_to_another() {
        let (first_tx, first_rx) = watch::channel(true);
        let (_second_tx, second_rx) = watch::channel(true);
        let source = ScopedSessionSource::new(
            key("parent"),
            [
                (principal("executor"), decision(first_rx)),
                (principal("reader"), decision(second_rx)),
            ],
        )
        .unwrap();

        let issued = source
            .authorize_source(&principal("executor"), &key("parent"))
            .await
            .unwrap();
        first_tx.send_replace(false);
        first_tx.send_replace(true);
        assert_eq!(issued.require_live(), Err(PlanError::AuthorityWithdrawn));
        assert_eq!(
            source
                .authorize_source(&principal("executor"), &key("parent"))
                .await
                .err(),
            Some(PlanError::AuthorityWithdrawn)
        );
        let reader = source
            .authorize_source(&principal("reader"), &key("parent"))
            .await
            .unwrap();
        assert_eq!(reader.require_live(), Ok(()));
        assert_eq!(
            source
                .authorize_source(&principal("executor"), &key("parent"))
                .await
                .err(),
            Some(PlanError::AuthorityWithdrawn)
        );
    }

    #[test]
    fn construction_rejects_more_than_the_grant_bound() {
        let mut senders = Vec::new();
        let grants: Vec<_> = (0..MAX_SCOPED_SOURCE_GRANTS + 1)
            .map(|index| {
                let (tx, rx) = watch::channel(true);
                senders.push(tx);
                (principal(&format!("svc-{index}")), decision(rx))
            })
            .collect();
        assert_eq!(
            ScopedSessionSource::new(key("parent"), grants).err(),
            Some(PlanError::Limit)
        );
        drop(senders);
    }
}
