//! AuthorizationAttempt history and transport-neutral consent prerequisites.
//!
//! The attempt aggregate owns one OAuth consent round trip. Its stream never
//! carries an authorization code, PKCE verifier, signed state, authorize URL,
//! token response, or provider error text. The control-facing helpers in this
//! module bind the immutable project, owner, release, app, and browser proof
//! before a custody capsule or redirect can be produced.

mod callback;
pub mod callback_gateway;
pub mod callback_transport;
mod consent;
mod constants;
mod decider;
mod post_exchange;
mod store;

pub use callback::{
    AuthorizationCodeExchanger, CallbackBindings, CallbackError, CallbackExchangeRoutes, CallbackOutcome,
    CallbackReply, CallbackRequest, CallbackSealer, CallbackService, CallbackSession, CallbackStateVerifier,
    CallbackStoreError, ClaimedCallback, RecoveryOutcome, SealedCallbackMaterial, VerifiedCallbackState,
};
pub use consent::{
    BrowserProof, CancelConnectOutcome, CancelConnectPrerequisites, ConsentAction, ConsentAuthorizer,
    ConsentCapsuleCleanup, ConsentCapsulePreparation, ConsentConnection, ConsentContext, ConsentCustody, ConsentError,
    ConsentMutation, ConsentMutationClaim, ConsentMutationCreate, ConsentMutationKey, ConsentMutationPhase,
    ConsentMutationStore, ConsentRedirect, ConsentService, ConsentStore, DenyAll, InMemoryConsentMutations,
    KvConsentMutations, ReadyStartConnect, ResolvedReconnect, ResolvedStartConnect, StartConnectOutcome,
    StartConnectPrerequisites,
};
pub use decider::{
    AttemptTransition, AuthorizationAttemptCommandError, AuthorizationAttemptEvent, AuthorizationAttemptEvolveError,
    AuthorizationAttemptState, AuthorizationAttemptTerminalReason, BeginAuthorization, authorization_status,
};
pub use post_exchange::{
    AccountIdentity, CustodyRouteError, DEFAULT_CUSTODY_TIMEOUT, IdentityError, IdentityProbeRequest,
    JetStreamPostExchangeStore, McpActivation, MissingAccountIdentity, MissingReleaseReader, MissingStageCustody,
    NatsAccountIdentityReceipts, NatsSecretExchangeClient, NatsStageCustody, PostExchangeError, PostExchangeOutcome,
    PostExchangeRequest, PostExchangeService, PostExchangeStore, PostExchangeStoreError, ProbedIdentity, ReleaseError,
    ReleaseReader, RuntimeReleaseReader, StageCustody, StageError, StagedBundleFacts, post_exchange_correlation,
};
pub use store::{
    AttemptStore, AuthorizationAttemptStore, AuthorizationAttemptStoreError, AuthorizationAttemptSubjects,
};
