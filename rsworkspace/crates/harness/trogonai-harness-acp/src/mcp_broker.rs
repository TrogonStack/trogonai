//! Host-owned MCP access for an ACP server that cannot own native transports.
//!
//! Native ACP sessions retain their own [`trogonai_harness_mcp`] runtime. A component session
//! instead receives this product boundary from its embedding host, keeping
//! transport, authentication, catalog epochs, and continuation state outside
//! the guest.

use async_trait::async_trait;
use trogonai_harness_host::CancelToken;
use trogonai_harness_mcp::call_result::CallResult;
use trogonai_harness_mcp::runtime::{
    CallMeta, DynamicToolAdmission, DynamicToolCaller, DynamicToolCatalog, DynamicToolDirectory, RuntimeError,
};
pub use trogonai_harness_mcp::{call_result, runtime};

/// The configured server a brokered tool belongs to, and the name that server
/// itself publishes the tool under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolOrigin {
    /// The configured server.
    pub server: String,
    /// The tool's original name on that server.
    pub tool: String,
}

/// Told the host-engine handle a brokered call runs under.
pub trait EngineRequestObserver {
    /// The handle the host engine assigned the call.
    fn engine_request(&self, handle: u64);
}

/// The MCP capability an ACP server may receive from its embedding host.
///
/// The inherited traits are the complete tool path ACP needs: catalog search
/// and selection, admission and argument validation, execution, and the
/// catalogue a code-mode program browses. Keeping them together makes a
/// partially configured broker unrepresentable.
#[async_trait(?Send)]
pub trait AcpMcpBroker: DynamicToolCatalog + DynamicToolAdmission + DynamicToolCaller + DynamicToolDirectory {
    /// Runs a retained selected tool and abandons the host operation when the
    /// turn is cancelled.
    ///
    /// `requests` hears the engine handle once the host assigns one.
    ///
    /// `meta` says what the MCP request's `_meta` carries about the calling
    /// tool call: its W3C trace context, so a traced server joins the turn's
    /// trace, and its idempotency key, so a server can recognise a rerun.
    ///
    /// `progress` receives host events the session must show while the call is
    /// running: model progress, input progress, URL completion, catalog and
    /// connection changes, and elicitation questions. The broker cancels an
    /// unanswered question so a stale reply cannot land later.
    async fn call_cancellable(
        &self,
        name: &str,
        arguments_json: &str,
        meta: CallMeta<'_>,
        cancel: &CancelToken,
        progress: &mut dyn for<'a> FnMut(&'a str),
        requests: Option<&dyn EngineRequestObserver>,
    ) -> Result<Option<CallResult>, RuntimeError>;

    /// Where the tool the model knows as `name` comes from, when the host
    /// holds it selected.
    ///
    /// Observation only: a host that cannot say leaves the call unannounced.
    fn origin(&self, _name: &str) -> Option<McpToolOrigin> {
        None
    }
}
