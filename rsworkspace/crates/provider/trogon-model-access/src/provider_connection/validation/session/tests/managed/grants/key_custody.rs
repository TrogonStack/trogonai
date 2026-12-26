//! Who may receive the key an active route pins, how long a release lasts, and what a rotation ends.
//! Custody decides each case itself, so no refusal here depends on route admission.

use std::{num::NonZeroU16, time::SystemTime};

use axum::http::Request;
use nkeys::KeyPair;
use tokio::time::timeout;
use tokio_rustls::rustls::pki_types::ServerName;
use trogon_credential_domain::{AuditCorrelationId, InjectionLocation, ReleaseHost};
use trogon_secrets_client::{ReleaseClient, ReleaseDestination, ReleaseError, ReleaseRequest};
use trogon_std::time::{EpochClock, FixedEpochClock, SystemClock};

use super::*;
use crate::provider_connection::{
    credential_release::{AuthorizedModelRequest, ModelCredentialRelease, ModelCredentialReleaseError},
    transport::{
        ProviderTransport,
        tests::custody_tests::{RUNTIME, VALIDATOR},
    },
    validation::{
        issuer::tests::{fixture_credential_header, local_tls_fixture},
        session::LiveBinding,
    },
};

/// A workload with no release policy for any provider key.
const UNAPPROVED: &str = "another-service";

/// Rotation comes last because nothing can restore the pinned version afterwards.
pub(super) async fn check(session: &ManagedSession, routes: &Arc<Routes>, policy: &Policy, custody: &SessionCustody) {
    let key = PinnedKey {
        session,
        routes,
        policy,
        custody,
        row: ProviderWire::for_driver(&policy.driver),
    };
    key.check_unauthorized().await;
    key.check_expiry().await;
    key.check_rotation().await;
}

struct PinnedKey<'a> {
    session: &'a ManagedSession,
    routes: &'a Arc<Routes>,
    policy: &'a Policy,
    custody: &'a SessionCustody,
    row: ProviderWire,
}

impl PinnedKey<'_> {
    async fn check_unauthorized(&self) {
        let (header, _) = fixture_credential_header(self.row.0);
        let tenant = &self.routes.tenant;
        let approved = self.custody.client();
        let other_tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
        for (request, reason) in [
            (self.request(&other_tenant, self.row.host(), header), "unknown_tenant"),
            (
                self.request(tenant, "other-provider.example", header),
                "policy_refused_host",
            ),
        ] {
            assert_eq!(self.denial(approved.release(&request)).await, reason);
        }
        for other in ["authorization", "x-api-key", "x-goog-api-key", "cf-aig-authorization"] {
            if other != header {
                let request = self.request(tenant, self.row.host(), other);
                assert_eq!(
                    self.denial(approved.release(&request)).await,
                    "policy_refused_injection_location",
                    "{other}"
                );
            }
        }
        let unapproved = self.custody.release_client(UNAPPROVED, SystemClock);
        let request = self.request(tenant, self.row.host(), header);
        assert_eq!(
            self.denial(unapproved.release(&request)).await,
            "policy_refused_runtime_service"
        );
        self.refuse_dispatch("unauthorized", unapproved, async {}, "policy_refused_runtime_service")
            .await;
    }

    async fn check_expiry(&self) {
        let authorized = self.authorize(self.custody.client()).await.unwrap();
        let valid_until = self.custody.audit.releases().last().unwrap().valid_until();
        let hold = authorized.hold_until();
        assert!(hold <= valid_until);
        assert!(matches!(
            authorized.into_request_at(hold),
            Err(ModelCredentialReleaseError::RequestExpired)
        ));

        // A release that arrives after its own limit is refused, however it was delayed.
        let late = FixedEpochClock(SystemTime::now() + AUTHORITY_LIFETIME);
        let released = self.custody.audit.releases().len();
        assert!(matches!(
            self.authorize(self.custody.release_client(RUNTIME, late)).await,
            Err(ModelCredentialReleaseError::Custody(ReleaseError::Expired))
        ));
        assert_eq!(self.custody.audit.releases().len(), released + 1);
    }

    /// Validation covered the replaced key, so no request may receive its replacement.
    async fn check_rotation(&self) {
        self.refuse_dispatch(
            "rotated",
            self.custody.client(),
            self.custody.rotate(),
            "static_version_mismatch",
        )
        .await;
        let version = self.custody.version;
        let (header, _) = fixture_credential_header(self.row.0);
        for runtime in [RUNTIME, VALIDATOR] {
            let client = self.custody.release_client(runtime, SystemClock);
            let request = || self.request(&self.routes.tenant, self.row.host(), header);
            for request in [
                request(),
                request().requiring_static_version(None),
                request().requiring_static_version(Some(version)),
                request().requiring_static_version(Some(version.next())),
            ] {
                assert_eq!(
                    self.denial(client.release(&request)).await,
                    "static_version_mismatch",
                    "{runtime}"
                );
            }
        }
    }

    fn request(&self, tenant: &TenantAccount, host: &str, header: &str) -> ReleaseRequest {
        ReleaseRequest::new(
            tenant.clone(),
            self.custody.key.clone(),
            ReleaseDestination::new(&ReleaseHost::new(host).unwrap(), NonZeroU16::new(443).unwrap()),
            InjectionLocation::header(header).unwrap(),
            AuditCorrelationId::new("key-custody").unwrap(),
        )
    }

    /// The reason custody recorded for a refusal the requester only sees as denied.
    async fn denial<T>(&self, release: impl Future<Output = Result<T, ReleaseError>>) -> &'static str {
        let audit = &self.custody.audit;
        let (released, denied) = (audit.releases().len(), audit.denials().len());
        assert!(matches!(release.await, Err(ReleaseError::Denied)));
        assert_eq!(audit.releases().len(), released);
        let denials = audit.denials();
        assert_eq!(denials.len(), denied + 1);
        denials[denied].reason().code()
    }

    async fn authorize<C: EpochClock>(
        &self,
        client: ReleaseClient<async_nats::Client, C>,
    ) -> Result<AuthorizedModelRequest<Vec<u8>>, ModelCredentialReleaseError> {
        let route = self.session.verify(self.routes).await.unwrap();
        let identity = route.identity();
        let LiveBinding {
            key,
            state,
            mappings,
            pin,
            ..
        } = self
            .routes
            .check_binding(&identity.project_id().value, &identity.primary().route)
            .await
            .unwrap();
        let uri = self.row.uri();
        ModelCredentialRelease::new(mappings, client)
            .authorize_pinned_request(
                &key,
                &state,
                &uri,
                AuditCorrelationId::new("key-custody").unwrap(),
                Request::post(uri.clone()).body(self.row.body("test")).unwrap(),
                (pin.version(), pin.credential_digest()),
            )
            .await
    }

    /// Sign a valid turn, change custody, then dispatch. The provider is never contacted, and the
    /// refused invocation stays spent.
    async fn refuse_dispatch(
        &self,
        turn: &str,
        client: ReleaseClient<async_nats::Client, SystemClock>,
        change: impl Future<Output = ()>,
        reason: &str,
    ) {
        let grant = self
            .routes
            .issue_primary(
                &self.session.history.runtime,
                &self.session.history.caller,
                &self.session.history.key,
                "attempt",
                &self.session.digest,
                self.policy,
            )
            .await
            .unwrap();
        let body = self.row.body("test");
        let request = PrimaryInvocation {
            id: grant.primary_invocation_id(turn).unwrap(),
            body: &body,
        };
        let proof = self
            .session
            .supervisor
            .prove_primary(grant.ticket(), self.policy.audience(), &request)
            .await
            .unwrap();
        let host = self.row.host();
        let (listener, connector, _) = local_tls_fixture(host).await;
        let transport = ProviderTransport::for_local_tls_fixture(
            self.row.uri(),
            listener.local_addr().unwrap(),
            ServerName::try_from(host).unwrap(),
            connector,
            Duration::from_secs(10),
        );
        change.await;
        let recorded = self
            .denial(async {
                match grant
                    .dispatch_using(&request, &proof, client, async { Ok(transport) })
                    .await
                {
                    Err(DispatchError::Custody) => Err::<(), _>(ReleaseError::Denied),
                    _ => panic!("{turn} dispatch must stop at custody"),
                }
            })
            .await;
        assert_eq!(recorded, reason);
        assert!(timeout(Duration::from_millis(100), listener.accept()).await.is_err());
        assert!(matches!(
            grant
                .dispatch_using(&request, &proof, self.custody.client(), async {
                    panic!("a refused invocation reached preflight again")
                })
                .await,
            Err(DispatchError::Admission(GrantError::Replay))
        ));
    }
}
