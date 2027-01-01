//! Typed seams between the broker and the rest of the secrets service.
//!
//! The broker owns admission, policy, material selection and event history.
//! Connector administration, provider HTTP effects and KSM/custody internals
//! stay behind these ports. A missing or unavailable prerequisite fails
//! closed; no port has a permissive default.

use std::error::Error;
use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use trogon_secret_store::TokenSetRef;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, CredentialOperationId, Digest,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{
    CredentialRefreshRef, CustodyOperationReceipt, CustodyOperationRef, CustodyRequestFailure, LiveCustodyResult,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquisitionEvidence, AcquisitionFailureReason, AcquisitionRecipient, AcquisitionRef,
    ReplyWithholdingReason, SealedCredentialReply,
};

use crate::ReleaseCaller;
use crate::broker_material::DurableRefreshDispatch;

/// Resolves the protected route's tenant account to its hierarchy node.
pub trait TenantDirectory: Send + Sync {
    /// Error raised when the tenant cannot be resolved.
    type Error: Error + Send + Sync + 'static;

    /// Returns the verified tenant node for an authenticated account.
    fn tenant_node(&self, tenant: &crate::TenantAccount) -> impl Future<Output = Result<NodeId, Self::Error>> + Send;
}

/// Monotonic restore epoch used to discard recovered publication rights.
pub trait RestoreFencePort: Send + Sync {
    /// Error raised when the fence cannot be read.
    type Error: Error + Send + Sync + 'static;

    /// Returns the current epoch.
    fn current(&self) -> impl Future<Output = Result<u64, Self::Error>> + Send;
}

/// Why the original reply was not published.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplyPublishError {
    /// Definitive evidence that no reply was sent.
    NotSent(ReplyWithholdingReason),
    /// The transport could not confirm publication.
    OutcomeUnknown,
}

/// Callback for the one original reply publication.
///
/// The broker reserves the publication durably before invoking this port and
/// records the observed result afterwards. Implementations must consume the
/// reply right once and report uncertainty when the transport cannot confirm
/// publication.
pub trait OriginalReplyPublisher {
    /// Publishes the sealed credential on the original caller's inbox.
    fn publish(
        &mut self,
        credential: SealedCredentialReply,
    ) -> impl Future<Output = Result<(), ReplyPublishError>> + Send;
}

/// Route-derived authority for one broker call.
///
/// The transport supplies the authenticated [`ReleaseCaller`]; the broker
/// supplies the derived acquisition reference and the digest of the exact
/// request bytes. Nothing in this context is caller-selected.
#[derive(Clone, Debug)]
pub struct AdmissionContext {
    caller: ReleaseCaller,
    acquisition_ref: AcquisitionRef,
    request_digest: Option<Digest>,
}

impl AdmissionContext {
    /// Binds a protected-route caller to one derived acquisition.
    pub fn new(caller: ReleaseCaller, acquisition_ref: AcquisitionRef, request_digest: Digest) -> Self {
        Self {
            caller,
            acquisition_ref,
            request_digest: Some(request_digest),
        }
    }

    /// Context for a metadata-only status read, which has no request bytes.
    pub fn for_status(caller: ReleaseCaller, acquisition_ref: AcquisitionRef) -> Self {
        Self {
            caller,
            acquisition_ref,
            request_digest: None,
        }
    }

    /// The authenticated caller from the protected route.
    pub fn caller(&self) -> &ReleaseCaller {
        &self.caller
    }

    /// The tenant account from the protected route.
    pub fn tenant(&self) -> &crate::TenantAccount {
        self.caller.tenant()
    }

    /// The runtime service from the protected route.
    pub fn runtime_service(&self) -> &trogon_credential_domain::RuntimeServiceId {
        self.caller.runtime_service()
    }

    /// The derived acquisition reference.
    pub fn acquisition_ref(&self) -> &AcquisitionRef {
        &self.acquisition_ref
    }

    /// SHA-256 of the exact admitted broker request bytes.
    pub fn request_digest(&self) -> Option<&Digest> {
        self.request_digest.as_ref()
    }

    /// Whether this context may call for `acceptance`.
    ///
    /// The acceptance must name this acquisition and request digest, and its
    /// recipient must be the authenticated runtime service.
    pub fn can_call(&self, acceptance: &AcquisitionEvidence) -> bool {
        self.request_digest.is_some()
            && acceptance.request_digest.as_option() == self.request_digest.as_ref()
            && self.verify_recipient(acceptance.recipient.as_option())
    }

    /// Whether `recipient` is the authenticated runtime service.
    pub fn verify_recipient(&self, recipient: Option<&AcquisitionRecipient>) -> bool {
        let Some(recipient) = recipient else {
            return false;
        };
        recipient
            .principal_id
            .as_option()
            .is_some_and(|principal| principal.value == self.runtime_service().as_str())
    }
}

/// Live admission facts for an accepted acquisition.
pub struct AdmittedAcquisition<L> {
    pub acceptance: AcquisitionEvidence,
    pub lease: L,
}

/// A live admission lease. It must be revalidated after every await.
pub trait AdmissionLease: Send + Sync {
    /// Error raised when the lease is no longer live.
    type Error: Error + Send + Sync + 'static;

    /// Fails when the grant, policy, recipient or registration was withdrawn.
    fn require_live(&self) -> Result<(), Self::Error>;

    /// The admission deadline.
    fn deadline(&self) -> Instant;
}

/// Trusted caller authorization before any material selection or read.
pub trait BrokerAdmission: Send + Sync {
    /// Error raised by the authoritative admission sources.
    type Error: Error + Send + Sync + 'static;
    /// Live lease returned with the admission facts.
    type Lease: AdmissionLease;

    /// Loads and verifies the acknowledged acceptance, invocation, grant,
    /// policy and executor binding for this call.
    fn admit(
        &self,
        context: &AdmissionContext,
        request: &AcquireCredentialRequest,
    ) -> impl Future<Output = Result<AdmittedAcquisition<Self::Lease>, Self::Error>> + Send;

    /// Authorizes a metadata-only status read. Unknown and unauthorized
    /// references must be indistinguishable.
    fn authorize_status(&self, context: &AdmissionContext) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Rechecks live authority after an await and before publication.
    fn reauthorize(
        &self,
        context: &AdmissionContext,
        lease: &Self::Lease,
        acceptance: &AcquisitionEvidence,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// The result of asking custody to dispatch one operation.
#[derive(Clone, Debug)]
pub enum CustodyDispatchOutcome {
    /// Custody settled successfully and sealed the result to the recipient.
    Acquired(LiveCustodyResult),
    /// Custody returned a metadata-only receipt.
    Receipt(CustodyOperationReceipt),
    /// Custody did not admit the dispatch or receipt read.
    RequestFailure(CustodyRequestFailure),
}

/// The result of reading one custody operation receipt.
#[derive(Clone, Debug)]
pub enum CustodyReceiptOutcome {
    /// An authoritative receipt.
    Receipt(CustodyOperationReceipt),
    /// No authoritative custody record was observed. This is not a failure.
    Unobserved,
    /// Custody did not admit the receipt read.
    RequestFailure(CustodyRequestFailure),
}

/// In-process port to the custody module.
///
/// Implementations must treat a replayed event as no dispatch right. Only the
/// original live writer with a committed dispatch intent may call `dispatch`.
pub trait AcquisitionCustody: Send + Sync {
    /// Error raised when the port itself cannot answer.
    type Error: Error + Send + Sync + 'static;

    /// Dispatches the operation using the original writer's acknowledged intent.
    fn dispatch(
        &self,
        dispatch: super::runtime::LiveCustodyDispatch<'_>,
    ) -> impl Future<Output = Result<CustodyDispatchOutcome, Self::Error>> + Send;

    /// Reads the authoritative receipt without material or provider I/O.
    fn receipt(
        &self,
        operation: &CustodyOperationRef,
    ) -> impl Future<Output = Result<CustodyReceiptOutcome, Self::Error>> + Send;
}

/// Key policy facts for one material use.
#[derive(Clone, Debug)]
pub struct KeyPolicyRequest {
    pub tenant_id: NodeId,
    pub acquisition_ref: AcquisitionRef,
    pub credential_operation_id: CredentialOperationId,
    pub credential_generation: u64,
    pub correlation_id: AuditCorrelationId,
}

/// The result of a key policy recheck.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyPolicyDecision {
    /// The tenant key remains eligible for this use.
    Eligible,
    /// The tenant key vetoes this use.
    Denied,
}

/// Rechecks tenant key eligibility after every material-related await.
pub trait KeyPolicy: Send + Sync {
    /// Error raised when key policy cannot be evaluated.
    type Error: Error + Send + Sync + 'static;

    /// Rechecks current key eligibility. Unavailable policy fails closed.
    fn recheck(&self, request: KeyPolicyRequest)
    -> impl Future<Output = Result<KeyPolicyDecision, Self::Error>> + Send;

    /// Rechecks the original token-set version after the refresh journal grants this sender its write right.
    fn recheck_refresh_sender(
        &self,
        request: KeyPolicyRequest,
        _dispatch: &DurableRefreshDispatch,
        _original: &TokenSetRef,
    ) -> impl Future<Output = Result<KeyPolicyDecision, Self::Error>> + Send {
        self.recheck(request)
    }
}

impl<K: KeyPolicy + ?Sized> KeyPolicy for Arc<K> {
    type Error = K::Error;

    async fn recheck(&self, request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        self.as_ref().recheck(request).await
    }

    async fn recheck_refresh_sender(
        &self,
        request: KeyPolicyRequest,
        dispatch: &DurableRefreshDispatch,
        original: &TokenSetRef,
    ) -> Result<KeyPolicyDecision, Self::Error> {
        self.as_ref().recheck_refresh_sender(request, dispatch, original).await
    }
}

/// The authenticated in-process caller of custody.
#[derive(Clone, Debug)]
pub struct CustodyCallContext {
    pub operation: CustodyOperationRef,
    pub correlation_id: AuditCorrelationId,
}

/// Admission facts custody needs before selecting or reading material.
#[derive(Clone, Debug)]
pub struct CustodyAdmissionGrant {
    pub acceptance: AcquisitionEvidence,
    pub credential_generation: u64,
}

/// Authorizes a custody dispatch before material selection.
pub trait CustodyAdmission: Send + Sync {
    /// Error raised by the authoritative custody sources.
    type Error: Error + Send + Sync + 'static;

    /// Verifies the committed broker intent, live binding and recipient.
    fn authorize(
        &self,
        context: &CustodyCallContext,
    ) -> impl Future<Output = Result<CustodyAdmissionGrant, Self::Error>> + Send;
}

/// A request to select, read and seal material inside custody.
#[derive(Clone, Debug)]
pub struct CustodyMaterialRequest {
    pub operation: CustodyOperationRef,
    pub acceptance: AcquisitionEvidence,
    pub credential_generation: u64,
    pub correlation_id: AuditCorrelationId,
}

/// The sealed result of one custody material operation.
#[derive(Clone, Debug)]
pub struct CustodyMaterialOutcome {
    pub access_metadata: trogonai_credential_broker_proto::v1alpha1::AcquiredAccessMetadata,
    pub sealed_reply: SealedCredentialReply,
}

/// Selects, reads and seals material behind the custody boundary.
///
/// This port is implemented by the existing custody/KSM integration. The
/// broker never sees plaintext and never chooses a secret, key or subject.
pub trait CustodyMaterial: Send + Sync {
    /// Error raised when material cannot be selected, read or sealed.
    type Error: Error + Send + Sync + 'static;

    /// Performs the material operation for an already authorized dispatch.
    fn acquire(
        &self,
        request: CustodyMaterialRequest,
    ) -> impl Future<Output = Result<CustodyMaterialOutcome, Self::Error>> + Send;

    /// Classifies a conclusive refusal. Returning `None` preserves uncertainty
    /// about any provider effect or custody write that may have happened.
    fn refusal(&self, _error: &Self::Error) -> Option<AcquisitionFailureReason> {
        None
    }
}

/// Write-ahead operations a custody material adapter may need before a
/// provider effect.
pub trait CustodyOperationWriter: Send + Sync {
    /// Error raised when the write-ahead append fails.
    type Error: Error + Send + Sync + 'static;

    /// Links a refresh owned by a credential stream before relying on it.
    fn link_refresh(
        &self,
        operation: &CustodyOperationRef,
        refresh: CredentialRefreshRef,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Reserves a consumptive provider exchange before sending it.
    fn reserve_consumptive_exchange(
        &self,
        operation: &CustodyOperationRef,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Builds a non-retryable acquisition failure.
pub fn acquisition_failure(
    reason: trogonai_credential_broker_proto::v1alpha1::AcquisitionFailureReason,
) -> trogonai_credential_broker_proto::v1alpha1::AcquisitionFailure {
    trogonai_credential_broker_proto::v1alpha1::AcquisitionFailure {
        reason: reason.into(),
        retry_after: Default::default(),
    }
}
