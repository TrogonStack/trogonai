//! Per-call connection seams from the session and its host.
//!
//! Catalog queries resolve the placeholder publication and authorization target
//! to the server they actually reach. Direct recovery needs a real per-server
//! publication. These turn-local seams cannot start replacement child processes;
//! connection lifecycle owners supply the actual attachment capability.

use std::sync::atomic::AtomicBool;

use trogonai_harness_host::attached_process::NoAttachedProcesses;
use trogonai_harness_host::{CancelToken, Environment};
use trogonai_harness_mcp::access_policy::Target;
use trogonai_harness_mcp::auth_effects::AuthEffectAccess;
use trogonai_harness_mcp::elicitation::Capabilities;
use trogonai_harness_mcp::features::tools::Limits;
use trogonai_harness_mcp::runtime::Access;
use trogonai_harness_mcp::server_runtime::connect::{BareProtocolDiagnostic, ServerConnect};
use trogonai_harness_mcp::server_runtime::connection::ConnectionControl;
use trogonai_harness_mcp::server_runtime::credential_lifecycle::CredentialLifecycle;
use trogonai_harness_mcp::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters;
use trogonai_harness_mcp::streamable_http::PostSeams;
use trogonai_harness_mcp::tool_subscription::{ReaderFinish, ReaderStatus};
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_types::ToolName;

use crate::mcp_session_seams::McpSessionSeams;
use crate::prompt::context::AcpContext;

/// Reports no finish reason, always.
///
/// The ACP dispatch loop outlives each call. Per-server subscription state is
/// retained in the session lease, not represented by a finished call reader.
pub(crate) struct NoReaderFinish;

impl ReaderStatus for NoReaderFinish {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

/// A permission rule set treated as [`trogonai_harness_mcp::server_runtime::access_view::RevokedTools`].
///
/// Named and shaped after [`crate::subagent_authority`]'s own private
/// `RuleRevocation`, which wraps a session's live
/// `ActiveSessionState::settings().permission_rules` the same way for the
/// same reason: a rule set is not itself the trait a query needs, and that
/// module already established that a session's rules, not
/// `trogonai_harness_mcp::server_runtime::access_view::NothingRevoked`, are what a caller
/// holding session state reaches for. Not a re-export of that type, which is
/// private to its own module; a second, small implementation of the same
/// idea, holding an owned clone rather than a `Ref` so it never has to be
/// held across an await the way that module's use of it never has to be
/// either.
///
/// The second field names the session's prompt-hook tools, which are the
/// host's to call and so are hidden from the model like a denied tool.
pub(crate) struct RuleRevocation<'rules> {
    pub rules: &'rules PermissionRuleSet,
    pub hidden: &'rules [String],
}

impl trogonai_harness_mcp::server_runtime::access_view::RevokedTools for RuleRevocation<'_> {
    fn revoked(&self, prefixed_name: &str) -> bool {
        if self.hidden.iter().any(|hidden| hidden == prefixed_name) {
            return true;
        }
        match ToolName::new(prefixed_name) {
            Ok(name) => self.rules.denies_all_targets_for_tool(&name),
            Err(_) => true,
        }
    }
}

/// The host capabilities every post a call makes needs.
///
/// `clock`/`timer` come straight off [`crate::server::ServerHost`];
/// `http` does not live there directly (`ServerHost` has no `http` field of
/// its own) but through its `platform: trogonai_harness_host::Host`, whose `Host::http()`
/// accessor is the actual seam, per this crate's `mcp_bridge` module doc.
pub(crate) fn post_seams<Transport>(ctx: &AcpContext<Transport>) -> PostSeams<'_> {
    let host = &ctx.handles().host;
    PostSeams {
        http: host.platform.http(),
        clock: host.clock.as_ref(),
        timer: host.timer.as_ref(),
    }
}

/// What renews the credentials a remote server is reached under, for one
/// call, cancelled the same way the rest of the call is.
pub(crate) fn credential_lifecycle<'call>(
    seams: &'call McpSessionSeams,
    cancel: &'call CancelToken,
) -> CredentialLifecycle<'call> {
    CredentialLifecycle {
        authorizer: &seams.authorizer,
        store: &seams.credentials,
        waiters: &NoLegacyUrlWaiters,
        cancel,
        budget: seams.credential_budget,
    }
}

/// What bounds one call: the caller's own cancel flag and the runtime's
/// retirement flag, both borrowed from `Arc`s the caller keeps alive for the
/// whole call.
pub(crate) fn connection_control<'call>(
    cancel_flag: &'call AtomicBool,
    retiring_flag: &'call AtomicBool,
) -> ConnectionControl<'call> {
    ConnectionControl {
        cancel_flag: Some(cancel_flag),
        lifecycle_cancel_flag: Some(retiring_flag),
        ..ConnectionControl::default()
    }
}

/// The authority one call is admitted under, against the placeholder target
/// described in this module's doc comment.
pub(crate) const fn auth_effect_access<'access>(
    access: Access<'access>,
    runtime_generation: u64,
) -> AuthEffectAccess<'access> {
    AuthEffectAccess {
        access,
        runtime_generation,
        target: Target::ToolServer(""),
    }
}

/// A publication naming no server, for the reasons this module's doc comment
/// gives for `target`: every one of the five forwards' underlying functions
/// replaces `server_name`/`server_instructions`/`transport`/`protocol` with
/// the real per-server values before a connection is opened, keeping only
/// `reserved` and `tracer` from what is built here.
pub(crate) fn tool_publication<Transport>(ctx: &AcpContext<Transport>) -> ToolPublication<'_> {
    ToolPublication {
        server_name: "",
        server_instructions: None,
        transport: trogonai_harness_mcp::contract::McpTransport::default(),
        protocol: trogonai_harness_mcp::protocol_negotiation::Protocol::default(),
        reserved: &NoReservedToolNames,
        tracer: &ctx.handles().host.tracer,
    }
}

/// A full [`ServerConnect`] for one call, from the pieces the functions above
/// built and the caller's own access.
#[expect(
    clippy::too_many_arguments,
    reason = "one call site per forward, and every argument names a distinct seam value; \
              bundling them into a struct would only move the same list, not shorten it"
)]
pub(crate) fn server_connect<'call>(
    publication: &'call ToolPublication<'call>,
    lifecycle: &'call CredentialLifecycle<'call>,
    control: ConnectionControl<'call>,
    access: AuthEffectAccess<'call>,
    environment: &'call dyn Environment,
    app_version: &'call str,
    limits: &'call Limits,
    elicitation: Capabilities,
    seams: PostSeams<'call>,
) -> ServerConnect<'call> {
    ServerConnect {
        publication,
        attach: &NoAttachedProcesses,
        seams,
        control,
        lifecycle,
        access,
        waiters: &NoLegacyUrlWaiters,
        environment,
        app_version,
        limits,
        elicitation,
        diagnostic: &BareProtocolDiagnostic,
    }
}
