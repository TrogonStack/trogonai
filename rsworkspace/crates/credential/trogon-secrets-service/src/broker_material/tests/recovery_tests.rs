use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, CredentialOperationId, GrantedAuthority, ProviderScope, ScopeEvidence, access_expiry::Evidence,
};
use trogonai_secrets_credentials_proto::v1alpha1::TokenBundle;

use super::*;

#[derive(Clone, Default)]
struct FakeRecoveryJournal {
    unsettled: Arc<Mutex<Option<UnsettledRefreshFacts>>>,
    committed: Arc<Mutex<Vec<(String, u64, TokenBundle)>>>,
    unknown: Arc<Mutex<Vec<(String, u64, u64)>>>,
    lost: Arc<Mutex<Vec<String>>>,
    widened: Arc<Mutex<Vec<String>>>,
}

impl RecoveryJournal for FakeRecoveryJournal {
    type Error = Infallible;

    async fn load_unsettled(&self, _secret_ref: &SecretRef) -> Result<Option<UnsettledRefreshFacts>, Self::Error> {
        Ok(self.unsettled.lock().unwrap_or_else(PoisonError::into_inner).clone())
    }

    async fn commit_recovered(
        &self,
        _secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        bundle_generation: u64,
        bundle: TokenBundle,
    ) -> Result<(), Self::Error> {
        self.committed.lock().unwrap_or_else(PoisonError::into_inner).push((
            operation_id.value,
            bundle_generation,
            bundle,
        ));
        *self.unsettled.lock().unwrap_or_else(PoisonError::into_inner) = None;
        Ok(())
    }

    async fn record_outcome_lost(
        &self,
        _secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        expected_bundle_generation: u64,
        fence: u64,
    ) -> Result<(), Self::Error> {
        let unsettled = self.unsettled.lock().unwrap_or_else(PoisonError::into_inner).take();
        assert_eq!(
            unsettled.map(|value| (value.expected_bundle_generation, value.fence)),
            Some((expected_bundle_generation, fence))
        );
        self.lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(operation_id.value);
        Ok(())
    }

    async fn record_expired_outcome_unknown(
        &self,
        _secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        expected_bundle_generation: u64,
        fence: u64,
        observed_at: SystemTime,
    ) -> Result<(), Self::Error> {
        let mut unsettled = self.unsettled.lock().unwrap_or_else(PoisonError::into_inner);
        let current = unsettled.as_mut().expect("unsettled");
        assert!(current.sender_expires_at.is_some_and(|expiry| observed_at >= expiry));
        current.outcome_unknown = true;
        self.unknown.lock().unwrap_or_else(PoisonError::into_inner).push((
            operation_id.value,
            expected_bundle_generation,
            fence,
        ));
        Ok(())
    }

    async fn load_terminal(&self, request: &RecoveryRequest) -> Result<Option<RecoveryOutcome>, Self::Error> {
        if self
            .lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&request.operation_id.value)
            || self
                .widened
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&request.operation_id.value)
        {
            return Ok(Some(RecoveryOutcome::ReconnectRequired));
        }
        if let Some((operation_id, generation, _)) =
            self.committed.lock().unwrap_or_else(PoisonError::into_inner).last()
            && operation_id == &request.operation_id.value
            && request.expected_bundle_generation.checked_add(1) == Some(*generation)
        {
            return Ok(Some(RecoveryOutcome::Committed {
                bundle_generation: *generation,
            }));
        }
        Ok(None)
    }

    async fn record_authority_widened(
        &self,
        _secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        _granted_authority: GrantedAuthority,
    ) -> Result<(), Self::Error> {
        self.widened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(operation_id.value);
        *self.unsettled.lock().unwrap_or_else(PoisonError::into_inner) = None;
        Ok(())
    }
}

struct FakeCandidates {
    candidate: Option<TokenSetCandidate>,
}

impl TokenSetCandidateSource for FakeCandidates {
    type Error = Infallible;

    async fn candidate(&self, _request: &RecoveryRequest) -> Result<Option<TokenSetCandidate>, Self::Error> {
        Ok(self.candidate.clone())
    }
}

#[tokio::test]
async fn candidate_reads_only_the_exact_successor_with_the_request_correlation() {
    #[derive(Clone)]
    struct CheckedStore;

    impl SecretStoreTokenSetGet for CheckedStore {
        async fn get_token_set(
            &self,
            token_set: &TokenSetRef,
            correlation_id: &trogon_credential_domain::AuditCorrelationId,
        ) -> Result<SecretMaterial, TokenSetStoreError> {
            assert_eq!(token_set, &store_ref(4));
            assert_eq!(correlation_id.as_str(), correlation().value);
            Err(TokenSetStoreError::Missing {
                token_set: token_set.clone(),
            })
        }
    }

    struct UnusedOpener;

    impl TokenSetOpener for UnusedOpener {
        async fn open(
            &self,
            _sealed: &[u8],
            _binding: &TokenSetSealBinding,
            _correlation_id: &AuditCorrelationId,
        ) -> Result<OpenedTokenSet, TokenSetOpenError> {
            panic!("the opener must not run when the successor is absent");
        }
    }

    let source = StoreTokenSetCandidate::new(CheckedStore, UnusedOpener);
    assert_eq!(source.candidate(&request()).await.expect("candidate"), None);
}

fn request() -> RecoveryRequest {
    RecoveryRequest {
        secret_ref: secret_ref(),
        operation_id: CredentialOperationId {
            value: "refresh-1".to_owned(),
        },
        expected_bundle_generation: 1,
        fence: 2,
        requested_scope: None,
        store_ref: store_ref(3),
        seal_binding: TokenSetSealBinding {
            tenant_id: tenant(),
            secret_ref: secret_ref(),
            purpose: CredentialPurpose::Live,
            bundle_generation: 2,
        },
        correlation_id: correlation(),
    }
}

fn authority() -> GrantedAuthority {
    GrantedAuthority {
        scopes: vec![ProviderScope {
            value: "read".to_owned(),
        }],
        resource_refs: Vec::new(),
        evidence: ScopeEvidence::ProviderReported.into(),
    }
}

fn candidate() -> TokenSetCandidate {
    TokenSetCandidate {
        secret_version_ref: SecretVersionRef {
            secret: buffa::MessageField::some(secret_ref()),
            version: 4,
        },
        access_expiry: AccessExpiry {
            evidence: Some(Evidence::Unknown(Box::default())),
        },
        refresh_token_expires_at: None,
        granted_scope: Some(vec!["read".to_owned()]),
    }
}

fn unsettled() -> UnsettledRefreshFacts {
    UnsettledRefreshFacts {
        operation_id: "refresh-1".to_owned(),
        expected_bundle_generation: 1,
        fence: 2,
        outcome_unknown: true,
        sender_expires_at: Some(UNIX_EPOCH + Duration::from_secs(100)),
    }
}

#[tokio::test]
async fn an_attributable_candidate_is_committed_without_a_provider_call() {
    let journal = FakeRecoveryJournal {
        unsettled: Arc::new(Mutex::new(Some(unsettled()))),
        ..Default::default()
    };
    let recovery = CredentialHistoryRecovery::new(
        journal.clone(),
        FakeCandidates {
            candidate: Some(candidate()),
        },
    );
    assert_eq!(
        recovery.recover(request(), authority()).await.expect("recover"),
        RecoveryOutcome::Committed { bundle_generation: 2 }
    );
    let committed = journal.committed.lock().unwrap();
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].0, "refresh-1");
    assert_eq!(committed[0].1, 2);
    assert_eq!(
        committed[0]
            .2
            .secret_version_ref
            .as_option()
            .map(|version| version.version),
        Some(4)
    );
    assert!(journal.lost.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_recovered_candidate_preserves_provider_scope_narrowing() {
    let journal = FakeRecoveryJournal {
        unsettled: Arc::new(Mutex::new(Some(unsettled()))),
        ..Default::default()
    };
    let recovery = CredentialHistoryRecovery::new(
        journal.clone(),
        FakeCandidates {
            candidate: Some(candidate()),
        },
    );
    let mut previous_authority = authority();
    previous_authority.scopes.push(ProviderScope {
        value: "write".to_owned(),
    });
    assert_eq!(
        recovery.recover(request(), previous_authority).await.expect("recover"),
        RecoveryOutcome::Committed { bundle_generation: 2 }
    );
    assert_eq!(
        journal.committed.lock().unwrap()[0].2.granted_authority.as_option(),
        Some(&authority())
    );
}

#[tokio::test]
async fn a_recovered_candidate_uses_the_pinned_request_scope_when_the_provider_omits_scope() {
    let journal = FakeRecoveryJournal {
        unsettled: Arc::new(Mutex::new(Some(unsettled()))),
        ..Default::default()
    };
    let mut replacement = candidate();
    replacement.granted_scope = None;
    let recovery = CredentialHistoryRecovery::new(
        journal.clone(),
        FakeCandidates {
            candidate: Some(replacement),
        },
    );
    let mut previous_authority = authority();
    previous_authority.scopes.push(ProviderScope {
        value: "write".to_owned(),
    });
    let mut recovery_request = request();
    recovery_request.requested_scope = Some(vec!["read".to_owned()]);
    assert_eq!(
        recovery
            .recover(recovery_request, previous_authority)
            .await
            .expect("recover"),
        RecoveryOutcome::Committed { bundle_generation: 2 }
    );
    let expected = GrantedAuthority {
        evidence: ScopeEvidence::DocumentedOmission.into(),
        ..authority()
    };
    assert_eq!(
        journal.committed.lock().unwrap()[0].2.granted_authority.as_option(),
        Some(&expected)
    );
}

#[tokio::test]
async fn a_missing_candidate_records_outcome_lost_instead_of_redispatching() {
    let journal = FakeRecoveryJournal {
        unsettled: Arc::new(Mutex::new(Some(unsettled()))),
        ..Default::default()
    };
    let recovery = CredentialHistoryRecovery::new(journal.clone(), FakeCandidates { candidate: None });
    assert_eq!(
        recovery.recover(request(), authority()).await.expect("recover"),
        RecoveryOutcome::ReconnectRequired
    );
    assert!(journal.committed.lock().unwrap().is_empty());
    assert_eq!(journal.lost.lock().unwrap().as_slice(), ["refresh-1".to_owned()]);
}

#[tokio::test]
async fn a_candidate_with_wider_scope_requires_reconnect() {
    let journal = FakeRecoveryJournal {
        unsettled: Arc::new(Mutex::new(Some(unsettled()))),
        ..Default::default()
    };
    let mut other = candidate();
    other.granted_scope = Some(vec!["admin".to_owned()]);
    let recovery = CredentialHistoryRecovery::new(journal.clone(), FakeCandidates { candidate: Some(other) });
    assert_eq!(
        recovery.recover(request(), authority()).await.expect("recover"),
        RecoveryOutcome::ReconnectRequired
    );
    assert!(journal.committed.lock().unwrap().is_empty());
    assert!(journal.lost.lock().unwrap().is_empty());
    assert_eq!(journal.widened.lock().unwrap().as_slice(), ["refresh-1".to_owned()]);
}

#[tokio::test]
async fn a_settled_operation_is_left_alone() {
    let journal = FakeRecoveryJournal::default();
    let recovery = CredentialHistoryRecovery::new(
        journal.clone(),
        FakeCandidates {
            candidate: Some(candidate()),
        },
    );
    assert_eq!(
        recovery.recover(request(), authority()).await.expect("recover"),
        RecoveryOutcome::NotUnsettled
    );
    assert!(journal.committed.lock().unwrap().is_empty());
    assert!(journal.lost.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_unmarked_dispatch_with_no_candidate_is_left_unsettled() {
    let journal = FakeRecoveryJournal {
        unsettled: Arc::new(Mutex::new(Some(UnsettledRefreshFacts {
            outcome_unknown: false,
            ..unsettled()
        }))),
        ..Default::default()
    };
    let recovery = CredentialHistoryRecovery::new(journal.clone(), FakeCandidates { candidate: None });
    assert_eq!(
        recovery
            .recover_at(request(), authority(), UNIX_EPOCH + Duration::from_secs(99),)
            .await
            .expect("recover"),
        RecoveryOutcome::NotUnsettled
    );
    assert!(journal.committed.lock().unwrap().is_empty());
    assert!(journal.unknown.lock().unwrap().is_empty());
    assert!(journal.lost.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_expired_unmarked_dispatch_without_a_candidate_is_fenced_and_settled_once() {
    let journal = FakeRecoveryJournal {
        unsettled: Arc::new(Mutex::new(Some(UnsettledRefreshFacts {
            outcome_unknown: false,
            ..unsettled()
        }))),
        ..Default::default()
    };
    let recovery = CredentialHistoryRecovery::new(journal.clone(), FakeCandidates { candidate: None });
    let observed_at = UNIX_EPOCH + Duration::from_secs(100);

    assert_eq!(
        recovery
            .recover_at(request(), authority(), observed_at)
            .await
            .expect("recover"),
        RecoveryOutcome::ReconnectRequired
    );
    assert_eq!(
        journal.unknown.lock().unwrap().as_slice(),
        [("refresh-1".to_owned(), 1, 2)]
    );
    assert_eq!(journal.lost.lock().unwrap().as_slice(), ["refresh-1".to_owned()]);

    assert_eq!(
        recovery
            .recover_at(request(), authority(), observed_at)
            .await
            .expect("retry"),
        RecoveryOutcome::ReconnectRequired
    );
    assert_eq!(journal.unknown.lock().unwrap().len(), 1);
    assert_eq!(journal.lost.lock().unwrap().len(), 1);
    assert!(journal.committed.lock().unwrap().is_empty());
}
