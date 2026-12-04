//! Assembling a per-call [`trogonai_harness_mcp::server_runtime::connect::ServerConnect`]
//! and [`trogonai_harness_mcp::server_runtime::discovery_pass::DiscoveryRun`] from a
//! headless `trogonai-agent ask` run's seams.
//!
//! Mirrors [`trogonai_harness_acp::prompt::mcp_runtime_adapter`]: the five MCP forwards in
//! [`super::mcp_bridge`] build one connect bundle from a handful of arguments
//! instead of each repeating the same construction. See that module's doc
//! comment for why `target`, fresh `WatchedServer` slices and fresh
//! `claimed` sets are placeholders here too.

mod constants;

use std::sync::atomic::AtomicBool;

use trogonai_harness_host::{CancelToken, Environment, HttpTransport};
use trogonai_harness_mcp::access_policy::Target;
use trogonai_harness_mcp::auth_effects::AuthEffectAccess;
use trogonai_harness_mcp::elicitation::Capabilities;
use trogonai_harness_mcp::runtime::Access;
use trogonai_harness_mcp::server_runtime::connect::{BareProtocolDiagnostic, ServerConnect};
use trogonai_harness_mcp::server_runtime::connection::ConnectionControl;
use trogonai_harness_mcp::server_runtime::credential_lifecycle::CredentialLifecycle;
use trogonai_harness_mcp::server_runtime::discovery_pass::DiscoveryRun;
use trogonai_harness_mcp::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters;
use trogonai_harness_mcp::streamable_http::PostSeams;
use trogonai_harness_mcp::tool_subscription::{ReaderFinish, ReaderStatus};
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_types::ToolName;

use super::mcp_bridge::HeadlessMcpCallSeams;
use super::mcp_seams::AskMcpSeams;
use super::run::AskContext;
pub use constants::NO_READER_FINISH;

/// Reports no finish reason, always.
///
/// Ask tracks no live change subscriptions between calls (see
/// [`AskContext::mcp_model_catalog_snapshot`]), so nothing here has opened a
/// reader that could have ended.
pub struct NoReaderFinish;

impl ReaderStatus for NoReaderFinish {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

/// A permission rule set treated as [`trogonai_harness_mcp::server_runtime::access_view::RevokedTools`].
pub struct RuleRevocation<'rules>(pub &'rules PermissionRuleSet);

impl trogonai_harness_mcp::server_runtime::access_view::RevokedTools for RuleRevocation<'_> {
    fn revoked(&self, prefixed_name: &str) -> bool {
        match ToolName::new(prefixed_name) {
            Ok(name) => self.0.denies_all_targets_for_tool(&name),
            Err(_) => true,
        }
    }
}

pub(crate) fn post_seams<'call, T: HttpTransport + Clone + 'static>(ctx: &'call AskContext<'_, T>) -> PostSeams<'call> {
    PostSeams {
        http: ctx.deps.host.http(),
        clock: ctx.clock.as_ref(),
        timer: ctx.timer.as_ref(),
    }
}

/// [`post_seams`]'s headless-call twin: builds the same [`PostSeams`] from a
/// [`HeadlessMcpCallSeams`] instead of an `&AskContext<'_, T>`, for the one
/// forward ([`super::mcp_bridge::mcp_call_tool`]) narrow enough to not need
/// `T` at all. Duplicated rather than shared behind a small trait because
/// the duplicate is ~10 lines and the alternative -- a trait both
/// `AskContext<'_, T>` and `HeadlessMcpCallSeams` implement -- would put a
/// new, contended signature in this file for every one of the other four
/// forwards that do not need it.
pub(crate) fn post_seams_headless(seams: &HeadlessMcpCallSeams) -> PostSeams<'_> {
    PostSeams {
        http: seams.host.http(),
        clock: seams.clock.as_ref(),
        timer: seams.timer.as_ref(),
    }
}

pub(crate) fn credential_lifecycle<'call>(
    seams: &'call AskMcpSeams,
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

pub(crate) fn tool_publication<'call, T: HttpTransport + Clone + 'static>(
    ctx: &'call AskContext<'_, T>,
) -> ToolPublication<'call> {
    ToolPublication {
        server_name: "",
        server_instructions: None,
        transport: trogonai_harness_mcp::contract::McpTransport::default(),
        protocol: trogonai_harness_mcp::protocol_negotiation::Protocol::default(),
        reserved: &NoReservedToolNames,
        tracer: ctx.tracer.as_ref(),
    }
}

/// [`tool_publication`]'s headless-call twin. See [`post_seams_headless`]
/// for why this is a duplicate rather than a shared abstraction.
pub(crate) fn tool_publication_headless(seams: &HeadlessMcpCallSeams) -> ToolPublication<'_> {
    ToolPublication {
        server_name: "",
        server_instructions: None,
        transport: trogonai_harness_mcp::contract::McpTransport::default(),
        protocol: trogonai_harness_mcp::protocol_negotiation::Protocol::default(),
        reserved: &NoReservedToolNames,
        tracer: seams.tracer.as_ref(),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "one call site per forward, and every argument names a distinct seam value"
)]
pub(crate) fn server_connect<'call>(
    seams: &'call AskMcpSeams,
    publication: &'call ToolPublication<'call>,
    lifecycle: &'call CredentialLifecycle<'call>,
    control: ConnectionControl<'call>,
    access: AuthEffectAccess<'call>,
    environment: &'call dyn Environment,
    elicitation: Capabilities,
    post: PostSeams<'call>,
) -> ServerConnect<'call> {
    ServerConnect {
        publication,
        attach: seams.attach.as_ref(),
        seams: post,
        control,
        lifecycle,
        access,
        waiters: &NoLegacyUrlWaiters,
        environment,
        app_version: &seams.app_version,
        limits: &seams.limits,
        elicitation,
        diagnostic: &BareProtocolDiagnostic,
    }
}

pub(crate) fn discovery_run<'call, T: HttpTransport + Clone + 'static>(
    ctx: &'call AskContext<'_, T>,
    seams: &'call AskMcpSeams,
    lifecycle: &'call CredentialLifecycle<'call>,
    runtime_generation: u64,
) -> DiscoveryRun<'call, 'static> {
    DiscoveryRun {
        attach: seams.attach.as_ref(),
        seams: post_seams(ctx),
        lifecycle,
        access: Access::Unrestricted,
        runtime_generation,
        waiters: &NoLegacyUrlWaiters,
        environment: ctx.environment.as_ref(),
        app_version: &seams.app_version,
        limits: &seams.limits,
        reserved: &NoReservedToolNames,
        diagnostic: &BareProtocolDiagnostic,
        reader: &NO_READER_FINISH,
        tracer: ctx.tracer.as_ref(),
    }
}

/// [`discovery_run`]'s headless-call twin. See [`post_seams_headless`] for
/// why this is a duplicate rather than a shared abstraction. `seams` here is
/// the [`AskMcpSeams`] the discovered runtime attaches to, the same value
/// [`discovery_run`]'s own `seams` parameter names; `call_seams` is the
/// [`HeadlessMcpCallSeams`] bundle standing in for `ctx`.
pub(crate) fn discovery_run_headless<'call>(
    call_seams: &'call HeadlessMcpCallSeams,
    seams: &'call AskMcpSeams,
    lifecycle: &'call CredentialLifecycle<'call>,
    runtime_generation: u64,
) -> DiscoveryRun<'call, 'static> {
    DiscoveryRun {
        attach: seams.attach.as_ref(),
        seams: post_seams_headless(call_seams),
        lifecycle,
        access: Access::Unrestricted,
        runtime_generation,
        waiters: &NoLegacyUrlWaiters,
        environment: call_seams.environment.as_ref(),
        app_version: &seams.app_version,
        limits: &seams.limits,
        reserved: &NoReservedToolNames,
        diagnostic: &BareProtocolDiagnostic,
        reader: &NO_READER_FINISH,
        tracer: call_seams.tracer.as_ref(),
    }
}
