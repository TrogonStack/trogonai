use trogon_decider_runtime::InMemoryStore;

use super::*;
use crate::{
    DeciderJournal, HttpAdmission, HttpAdmissionFailure, HttpAdmissionRequest, HttpProofError, RelayConfirmationKey,
    RelayFetch, RelayFetchClient, RelayFetchResponse, RelayTransport, ReplayStatus, SignedRelayRequest,
};

mod model_gateway_tests;

struct RegisteredReplicas([WorkloadKeys; 2]);

impl WorkloadConfirmationKeySource for RegisteredReplicas {
    fn key_for<'a>(
        &'a self,
        principal: &'a WorkloadPrincipal,
        thumbprint: &'a Digest,
    ) -> WorkloadConfirmationKeyFuture<'a> {
        match self.0.iter().find(|entry| &entry.principal == principal) {
            Some(entry) => entry.key_for(principal, thumbprint),
            None => Box::pin(async { Err(WorkloadConfirmationKeyError::NotFound) }),
        }
    }
}

struct SignOnly;

impl RelayTransport for SignOnly {
    type Error = std::convert::Infallible;

    async fn send(&self, _: SignedRelayRequest) -> Result<RelayFetchResponse, Self::Error> {
        panic!("admission must not send a provider request")
    }
}

pub(super) fn sign(fetch: &RelayFetch, seed: u8) -> SignedRelayRequest {
    let key = RelayConfirmationKey::from_seed([seed; 32]).expect("confirmation key");
    RelayFetchClient::new(proxy_binding().relay_origin, key, SignOnly)
        .expect("client")
        .sign(fetch)
        .expect("signed request")
}

pub(super) fn request(signed: &SignedRelayRequest) -> HttpAdmissionRequest<'_> {
    HttpAdmissionRequest::new(signed.method(), signed.url(), signed.headers(), signed.body())
}

fn fetch(grant: &ConnectionGrantRef) -> RelayFetch {
    RelayFetch::get(
        grant.clone(),
        ProxyBindingId {
            value: BINDING_ID.to_owned(),
        },
        InvocationId {
            value: "shared-invocation".to_owned(),
        },
        "/api/files.info?file=F1",
        1_000,
        1_030,
    )
}

fn replica_grant(
    grant: &ConnectionGrantRef,
    principal: &WorkloadPrincipal,
    key: &AttestedConfirmationKey,
) -> (ConnectionGrantRef, ConnectionGrantRead) {
    let mut terms = workload_terms(grant, key);
    let Some(connection_grant_terms::Holder::Workload(holder)) = terms.holder.as_mut() else {
        panic!("expected workload holder");
    };
    holder.principal = MessageField::some(principal.clone());
    terms.authority_ceiling.as_option_mut().expect("ceiling").http_requests =
        MessageField::some(HttpRequestRestrictions {
            rules: vec![HttpRequestRule {
                host: proxy_binding().upstream,
                methods: vec![HttpMethod::HTTP_METHOD_GET.into()],
                path_prefix: "/api/files.info".to_owned(),
            }],
        });
    (
        grant.clone(),
        grant_read_for(ConnectionGrantLifecycle::Activated, grant, terms),
    )
}

#[tokio::test]
async fn signed_replica_requests_use_their_own_keys_and_nonce_namespaces_alongside_a_session() {
    let first = workload_principal();
    let second = WorkloadPrincipal {
        spiffe_id: "spiffe://example.test/files/replica-2".to_owned(),
        ..workload_principal()
    };
    let grant_a = workload_grant_ref("grant-a");
    let grant_b = workload_grant_ref("grant-b");
    let mismatched = workload_grant_ref("grant-mismatched");
    let key_a = attested_key(11);
    let key_b = attested_key(12);
    let session_key = attested_key(99);
    let mut session = terms();
    session.confirmation_key_thumbprint = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: URL_SAFE_NO_PAD.decode(session_key.key_id()).expect("thumbprint"),
    });
    let grants = GrantMap(vec![
        replica_grant(&grant_a, &first, &key_a),
        replica_grant(&grant_b, &second, &key_b),
        replica_grant(&mismatched, &first, &key_b),
        (
            grant_ref(),
            grant_read_with_terms(ConnectionGrantLifecycle::Activated, session),
        ),
    ]);
    let resolver = ConnectorHttpGrantResolver::new(
        grants,
        vec![proxy_binding()],
        ConfirmationKeyring::new(vec![session_key]).expect("Session keyring"),
    )
    .expect("resolver")
    .with_tenant(TENANT)
    .with_workload_keys(Arc::new(RegisteredReplicas([
        WorkloadKeys {
            principal: first,
            keys: vec![key_a],
        },
        WorkloadKeys {
            principal: second,
            keys: vec![key_b],
        },
    ])))
    .with_clock(Arc::new(FixedClock(1_000)));
    let relay = HttpAdmission::with_resolver(DeciderJournal::new(InMemoryStore::new()), TENANT, resolver)
        .expect("admission")
        .with_clock(Arc::new(FixedClock(1_000)));
    let import = |grant: &ConnectionGrantRef| {
        fetch(grant)
            .with_file_import_id(file_import_id())
            .with_provider_account(provider_account("T123"))
    };

    let other_signer = sign(&import(&grant_a), 12);
    assert!(matches!(
        relay.admit(&request(&other_signer), 7).await,
        Err(HttpAdmissionFailure::Proof(HttpProofError::SignatureInvalid))
    ));
    let other_registration = sign(&import(&mismatched), 12);
    assert!(matches!(
        relay.admit(&request(&other_registration), 7).await,
        Err(HttpAdmissionFailure::Proof(HttpProofError::Grant(
            HttpGrantError::ConfirmationKeyUnavailable
        )))
    ));

    for (grant, seed) in [(&grant_a, 11), (&grant_b, 12)] {
        let signed = sign(&import(grant), seed);
        let request = request(&signed);
        let claimed = relay.admit(&request, 7).await.expect("distinct grant claim");
        assert_eq!(claimed.binding_ref().grant_ref.as_option(), Some(grant));
        assert_eq!(claimed.file_import_id(), Some(&file_import_id()));
        assert_eq!(claimed.provider_account(), Some(&provider_account("T123")));
        assert!(claimed.binding().is_workload());
        assert!(matches!(
            relay.admit(&request, 7).await,
            Err(HttpAdmissionFailure::Replay(ReplayStatus::Claimed))
        ));
    }

    let signed = sign(&fetch(&grant_ref()), 99);
    let session = relay.admit(&request(&signed), 7).await.expect("Session claim");
    assert_eq!(session.binding_ref().grant_ref.as_option(), Some(&grant_ref()));
    assert!(!session.binding().is_workload());
    assert!(session.file_import_id().is_none());
    assert!(session.provider_account().is_none());
}
