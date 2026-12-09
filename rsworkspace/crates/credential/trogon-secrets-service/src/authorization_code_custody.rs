//! Native OAuth authorization-code custody (ADR#0094 Decision 4, ADR#0095
//! Decisions 5 and 12).
//!
//! The connections service calls [`ExchangeAuthorizationCode`] after its
//! callback claim and `StartCodeExchange` are durable. This module admits the
//! exact attempt, ConnectorRelease, ProviderApp and reviewed provider profile,
//! writes its own exchange claim before touching the PKCE capsule or the
//! sealed code, performs one provider code exchange, and hands the resulting
//! token material to the stage lifecycle through a narrow port.
//!
//! A claim is one-shot. Only the caller that wins it receives a send right;
//! a replay, a lost response, or a crash after the claim has no send right and
//! recovers by reading the stage, never by calling the provider again.
//!
//! [`ExchangeAuthorizationCode`]: trogonai_proto::secrets::exchange::v1alpha1::ExchangeAuthorizationCodeRequest

mod admission;
mod custody;
mod history_admission;
mod journal;
mod ports;
mod startup;
mod state_binding;
mod transport;
mod wire;

#[cfg(test)]
mod tests;

pub use admission::{
    AdmissionDenial, AdmittedAuthorizationCodeExchange, AdmittedExchangeCaller, AuthorizationAttemptSource,
    AuthorizationCodeAdmission, AuthorizationCodeAdmissionError, AuthorizationCodeAdmissionVerifier,
    CallerAdmissionError, CodeExchangeProfileSource, ExchangeCaller, ExchangeCallerError, ExchangeCallerRegistry,
    ProfileSourceError, RegisteredExchangeCallers, ReviewedCodeExchangeProfile,
};
pub use custody::{AuthorizationCodeCustody, ExchangeFailure, ExchangeOutcome, ExchangeRecoveryOutcome};
#[cfg(feature = "connector-authority")]
pub use history_admission::{
    ConnectorAttemptReader, ConnectorAuthorizationAttemptSource, ConnectorCodeExchangeProfileSource,
    ConnectorExchangeHistory, ConnectorExchangeHistoryError, UnavailableCallbackMetadata,
};
pub use journal::{
    EXCHANGE_JOURNAL_BUCKET, EXCHANGE_JOURNAL_MIN_MAX_AGE, ExchangeJournalStore, JetStreamExchangeJournalStore,
    JetStreamExchangeJournalStoreError, JournalStoreError, StoreExchangeJournal, StoredExchangeJournalEntry,
};
pub use ports::{
    AuthorizationCodeEffect, AuthorizationCodeEffectRequest, AuthorizationCodeStage, CapsuleConsumeFailure,
    CapsuleCustodyConsumer, ClaimOutcome, DurableExchangeClaim, ExchangeClaim, ExchangeJournal, ExchangeOperationId,
    ExchangeOperationIdError, ExchangeRecord, ExchangeStateBinder, OpenFailure, OpenedAuthorizationCode,
    PkceCapsuleConsumer, ProviderGrantCodeExchange, RecordedExchangeFailure, SealedAuthorizationCodeOpener,
    SealedMaterialOpenError, SealedVerifierOpener, StageAuthorizationCodeRequest, StageFailure,
    StagedAuthorizationCode, StateBindError, VerifiedExchangeIntent, XkeySealedCodeOpener, XkeySealedVerifierOpener,
};
#[cfg(feature = "connector-authority")]
pub use startup::{ConnectorNativeCodeExchange, connector_native_code_exchange};
pub use startup::{NativeCodeExchange, NativeCodeExchangeError};
pub use state_binding::OAuthExchangeStateBinder;
pub use transport::{AuthorizationCodeExchangeServer, AuthorizationCodeExchangeServerError};
pub use wire::{
    EXCHANGE_AUTHORIZATION_CODE_SUBSCRIPTION, EXCHANGE_DEADLINE, ExchangeAuthorizationCodeAnswer,
    ExchangeAuthorizationCodeReply,
};
