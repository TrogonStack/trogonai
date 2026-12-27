//! Agent Vault contracts (ADR#0119): four event envelopes and four state
//! snapshots, one pair per stream, with event and snapshot codecs for the
//! decider runtime.

mod codec;

pub use crate::r#gen::trogonai::agent_vault::processor::v1alpha1 as processor_v1alpha1;
pub use crate::r#gen::trogonai::agent_vault::service::v1alpha1 as service_v1alpha1;
pub use crate::r#gen::trogonai::agent_vault::state::v1alpha1 as state_v1alpha1;
pub use crate::r#gen::trogonai::agent_vault::types::v1alpha1 as types_v1alpha1;
pub use crate::r#gen::trogonai::agent_vault::v1alpha1;

pub use codec::{AgentVaultEventPayloadError, AgentVaultStateSnapshotPayloadError};
pub use processor_v1alpha1::__buffa::oneof::sandbox_bind_reply::Outcome as SandboxBindReplyCase;
pub use processor_v1alpha1::__buffa::oneof::trusted_fill_reply::Outcome as TrustedFillReplyCase;
pub use processor_v1alpha1::__buffa::oneof::trusted_fill_request::Action as TrustedFillRequestCase;
pub use service_v1alpha1::__buffa::oneof::agent_vault_query::Query as AgentVaultQueryCase;
pub use service_v1alpha1::__buffa::oneof::agent_vault_query_reply::Reply as AgentVaultQueryReplyCase;
pub use service_v1alpha1::__buffa::oneof::agent_vault_request::Command as AgentVaultRequestCase;
pub use v1alpha1::__buffa::oneof::agent_vault_event::Event as AgentVaultEventCase;
pub use v1alpha1::__buffa::oneof::vault_item_event::Event as VaultItemEventCase;
pub use v1alpha1::__buffa::oneof::vault_use_attempt_event::Event as VaultUseAttemptEventCase;
pub use v1alpha1::__buffa::oneof::vault_use_grant_event::Event as VaultUseGrantEventCase;
