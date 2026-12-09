//! ProviderAccountClaim history: exact provider-account dedupe under one boundary.
//!
//! A claim is keyed by the custody-derived canonical fingerprint, never by a
//! provider account id. Its stream holds the fingerprint and the current
//! holder only; personal data stays in the erasable ProviderAccountProfile.
//! The connections service is the only writer.

mod decider;
mod store;

pub use decider::{
    BindProviderAccount, ClaimTransition, HoldProviderAccount, HoldProvisionedAccount,
    ProviderAccountClaimCommandError, ProviderAccountClaimEvent, ProviderAccountClaimEvolveError,
    ProviderAccountClaimState, ReholdProviderAccount, ReleaseProviderAccount, claim_id_for_fingerprint,
};
pub use store::{ProviderAccountClaimStore, ProviderAccountClaimStoreError, ProviderAccountClaimSubjects};
