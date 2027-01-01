//! Typed host-supplied project context providers for direct SDK profiles.
//!
//! Profiles use [`EmptyContextProvider`] by default and never probe ambient
//! disk instruction files. Callers that want static or transient project
//! context inject a [`ContextProvider`] explicitly through
//! [`crate::HostProfile::with_context_provider`].

pub use trogonai_harness_agent::context_contract::{
    ContextDelivery, ContextDeliveryError, ContextOmissionInput, ContextOmissionSummary, ContextOmissionSummaryBuilder,
    ContextProvider, ContextTurnId, EmptyContextProvider, GatheredContextSnapshot, GatheredContribution,
    InitialContextInput, Interactivity, LaterContextInput, OmissionReason, ProviderContext, StaticContextInput,
    TransientContextInput, no_applicable_project_context,
};
