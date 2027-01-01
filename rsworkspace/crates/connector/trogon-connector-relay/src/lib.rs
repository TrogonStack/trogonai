#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "Relay execution and journaling form one invocation lifecycle; shared admission, journal, and egress types keep the signed-request and durable-settlement invariants together."
    )
)]

//! Protected Connector relay and MCP execution.
//!
//! The only credential acquisition route is the native Credential Broker's
//! protected Core NATS endpoint. A binding that requires the broker cannot
//! fall back to the legacy trusted-use resolve path: a missing route, reply
//! key, admission proof, or broker response fails closed.

pub mod acquisition;
pub mod client;
pub mod execution;
pub mod journal;
pub mod linear;

pub use client::{
    HttpsRelayTransport, RelayClientError, RelayConfirmationKey, RelayFetch, RelayFetchClient, RelayFetchResponse,
    RelayRequestError, RelayTransport, RelayTransportError, SignedRelayRequest,
};

pub use acquisition::{
    AcquireCredentialRequest, AcquisitionClientError, AcquisitionOutcome, BrokerAcquisitionClient,
    BrokerAcquisitionConfig, BrokerMethod, BrokerRoute, BrokerRouteError, BrokerServiceXkey, BrokerServiceXkeyError,
    CredentialMaterial, ExecutorXkey, ExecutorXkeyError, ExpectedAcquisitionError, RequestDigest,
    SealedCredentialError, VerifiedCredential,
};
pub use execution::http_listener::{
    DEFAULT_HANDSHAKE_TIMEOUT, DEFAULT_MAX_CONNECTIONS, HttpsListenerConfig, HttpsListenerConfigError, IngressService,
    IngressServiceFactory, OwnerFence, OwnerFenceError, RelayTlsConfig, RelayTlsFiles, SupervisedHttpsListener,
    TlsConfigError,
};
pub use execution::http_startup::{
    ConnectionAuditConfig, ConnectorAuthorityConfig, ConnectorAuthorityConfigError, ConnectorHistoryConfig,
    ConnectorRuntimeConfig, LiveAuthority, LiveAuthorityInputs, ProductionConnectorAdmission, ProductionRelayRuntime,
    ProtectedBroker, ProtectedJournal, RegisteredResponsePolicy, RelayBindingProfile, RelayIngressFactory,
    RelayIngressFactoryError, RelayJournalConfig, RelayJournalConfigError, RelayProductionInputs, RelayRuntime,
    RelayStartupConfig, RelayStartupError, RestoreFenceConfig, RestoreFenceConfigError, ValidatedRelayStartup,
};
pub use execution::{
    AcceptanceAcknowledgement, AcquisitionPort, AcquisitionRefusal, AdmissionError, AdmittedHttpBinding,
    AdmittedHttpRequest, AdmittedInvocation, AdmittedMcpGrant, AttestedConfirmationKey, AttestedKeyError, AuditReceipt,
    AuthoritativeAttribution, BrokerOnlyAcquisition, BrokerOnlyAcquisitionError, ConcurrencyBudget,
    ConfirmationKeyring, ConfirmationKeyringError, ConnectionAuditAdapterError, ConnectionAuditSink,
    ConnectionAuditWriterAdapter, ConnectionGrantSource, ConnectionPermitSource, ConnectorBindingSource,
    ConnectorHttpGrantResolver, ConnectorHttpGrantResolverError, ConnectorIngressAdmission, EgressPolicy,
    HttpAdmission, HttpAdmissionFailure, HttpAdmissionRequest, HttpAdmissionSetupError, HttpEffect, HttpEffectBinding,
    HttpEffectError, HttpEffectPort, HttpEffectResponse, HttpGrantError, HttpGrantResolver, HttpInvocationDenial,
    HttpInvocationRevalidator, HttpProofError, HttpRelayExecutionError, HttpRelayExecutor, HttpRequestFacts,
    HttpResponseRejection, JournaledHttpError, JournaledHttpExecutor, JournaledHttpOutcome, JournaledMcpError,
    JournaledMcpExecutor, JournaledMcpOutcome, LiveConnection, LiveConnectionSource, LiveHttpAuthentication,
    McpAuditAcceptancePort, McpAuthorityError, McpEffectPort, McpEgressBindingId, McpEgressEffect, McpEgressPort,
    McpEgressRequest, McpExecutionAuthority, McpExecutionAuthorityParts, McpExecutionError, McpInvocationDenial,
    McpInvocationRevalidator, McpJournalNotSentReason, McpReplayStatus, McpRequestError, McpResponseError,
    McpRevalidatedAuthority, McpSendAuthorization, McpSignedRequestIdentity, McpToolExecutor, McpToolRequest,
    McpToolResponse, McpUnknownOutcomeReason, ProviderResponseObservation, RelayJournalCorrelation, ReplayStatus,
    ResolvedHttpGrant, RevalidatedAuthority, RevalidationRequest, SendAuthorization, StaticHttpGrantResolver,
    TransportError, TransportLimits, VerifiedHttpInvocation, WorkloadConfirmationKeyError,
    WorkloadConfirmationKeyFuture, WorkloadConfirmationKeySource,
};
pub use execution::{MAX_NATIVE_RESPONSES_ERROR_BYTES, is_native_responses_content_type};
pub use journal::{
    ClaimInvocation, DeciderJournal, FenceOwner, JetStreamRelayJournal, JournalError, RecordAcceptance,
    RecordSendIntent, RecordTerminal, RelayCommandError, RelayCompletion, RelayCompletionDetails, RelayEvolveError,
    RelayInvocationEvent, RelayInvocationKey, RelayInvocationKeyError, RelayInvocationState,
    RelayInvocationTerminalReason, RelayJournal, RelayJournalError, RelayPhase, RelaySubjects, jetstream_journal,
    protected_relay_stream_config, provision_jetstream_journal,
};
pub use linear::{
    LINEAR_IDENTITY_QUERY, LinearIdentity, LinearProviderTransport, LinearReadClient, LinearReadError,
    ProviderHttpResponse,
};

fn is_signed_header_name_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
}
