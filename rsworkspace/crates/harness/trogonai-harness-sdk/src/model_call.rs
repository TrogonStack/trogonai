//! Typed per-model-call policy hooks and plugins for direct SDK profiles.
//!
//! Profiles run with no model-call hook by default. Callers can inject either
//! an [`Arc<dyn ModelCallHook>`](std::sync::Arc) or a bounded
//! [`ModelCallPlugin`] wrapping a [`ModelCallConnector`] through
//! [`crate::HostProfile::with_model_call_hook`] or
//! [`crate::HostProfile::with_model_call_plugin`].
//!
//! [`ModelCallPlugin::new`] withholds conversation excerpts by default.
//! A `before_call` error or invalid append aborts dispatch to the provider.
//! An `after_call` error or invalid notice suppresses only the plugin notice.
//! The turn continues.

pub use trogonai_harness_agent::model_call_hook::{
    CallMessages, ModelCallHook, ModelCallIndex, ModelCallReport, ModelStepReport,
};
pub use trogonai_harness_agent::model_call_plugin::ModelCallPlugin;
pub use trogonai_harness_host::model_call_plugin::{
    AfterCall, BeforeCall, CallDecision, CallIndex, ConversationShape, Excerpt, ExcerptRole, MAX_APPEND_BYTES,
    MAX_EXCERPT_BYTES, MAX_EXCERPTS, MAX_NOTICE_BYTES, ModelCallConnector, ModelCallPluginError, checked_notice,
};
