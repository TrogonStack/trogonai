//! Explicit services for embedded sessions. The application owns service lifetimes.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub use trogonai_harness_acp::mcp_broker::{self as mcp, AcpMcpBroker};
pub use trogonai_harness_acp::subagent_backend::{SubagentBackendFactory, SubagentBackendFamily};
pub use trogonai_harness_agent::repeated_reads::DuplicateReadPolicy;
pub use trogonai_harness_agent::runtime_config::RequestPolicy;
pub use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::{ChildSessionStart, RuntimeBackend};
pub use trogonai_harness_agent::tool_schema_advertisement::{SchemaKeyOrder, ToolAdvertisementPolicy, ToolSchemaOrder};
pub use trogonai_harness_host::{CancelToken, language_services, script_sandbox};
pub use trogonai_harness_permissions::approval_policy::{
    ApprovalContext, ApprovalDecisionPolicy, ApprovalOrigin, ApprovalPolicyDecision,
};
pub use trogonai_harness_session::store::SessionStore;
use trogonai_harness_tooling::Registry;
use trogonai_harness_tools::lsp::LspTool;
use trogonai_harness_tools::mcp_meta::{McpSearchToolsTool, McpSelectToolTool};

use crate::{Error, HostProfile};

#[derive(Clone, Default)]
pub(crate) struct Services {
    pub(crate) requests: RequestPolicy,
    pub(crate) approval: Option<Arc<dyn ApprovalDecisionPolicy>>,
    pub(crate) children: Option<Rc<dyn SubagentBackendFactory>>,
    pub(crate) broker: Option<Arc<dyn AcpMcpBroker>>,
    language: Option<(Arc<dyn language_services::LanguageServices>, Duration)>,
    pub(crate) sandbox: Option<Arc<dyn script_sandbox::ScriptSandbox>>,
    pub(crate) writes: bool,
}

impl HostProfile {
    /// Control request presentation without changing tool admission.
    #[must_use]
    pub fn with_request_policy(mut self, policy: RequestPolicy) -> Self {
        self.services.requests = policy;
        self
    }

    /// Require additional review or revalidation of admitted calls. Denied calls stay denied.
    #[must_use]
    pub fn with_approval_policy(mut self, policy: Arc<dyn ApprovalDecisionPolicy>) -> Self {
        self.services.approval = Some(policy);
        self
    }

    /// Offer child sessions only to parents authorized by this backend.
    #[must_use]
    pub fn with_subagent_backend(mut self, backend: Rc<dyn SubagentBackendFactory>) -> Self {
        self.services.children = Some(backend);
        self
    }

    /// Select and invoke tools through this broker without opening native transports.
    #[must_use]
    pub fn with_mcp_broker(mut self, broker: Arc<dyn AcpMcpBroker>) -> Self {
        self.services.broker = Some(broker);
        self
    }

    /// Offer language queries through a host-managed server.
    pub fn with_language_services(
        mut self,
        services: Arc<dyn language_services::LanguageServices>,
        deadline: Duration,
    ) -> Result<Self, Error> {
        if deadline.is_zero() {
            return Err(Error::InvalidInput("language queries require a positive deadline"));
        }
        self.services.language = Some((services, deadline));
        Ok(self)
    }

    /// Run programs in this sandbox. Each nested call still requires admission.
    #[must_use]
    pub fn with_script_sandbox(mut self, sandbox: Arc<dyn script_sandbox::ScriptSandbox>) -> Self {
        self.services.sandbox = Some(sandbox);
        self
    }

    /// Ask the factory for staged workspace writes. Fails at open if unavailable.
    #[must_use]
    pub fn with_file_writes(mut self) -> Self {
        self.services.writes = true;
        self
    }
}

impl Services {
    pub(crate) fn needs_effects(&self) -> bool {
        self.writes || self.children.is_some() || self.broker.is_some() || self.sandbox.is_some()
    }

    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "ACP dispatches registry tools on the session thread"
    )]
    pub(crate) fn register(&self, registry: &mut Registry) -> Result<(), Error> {
        let register = |error: trogonai_harness_tooling::RegistryError| Error::Runtime(error.to_string());
        if let Some(broker) = &self.broker {
            registry
                .register(Arc::new(McpSearchToolsTool::new().searching(broker.clone())))
                .map_err(register)?;
            registry
                .register(Arc::new(McpSelectToolTool::new().selecting(broker.clone())))
                .map_err(register)?;
        }
        if let Some((services, deadline)) = &self.language {
            registry
                .register(Arc::new(LspTool::new(services.clone(), *deadline)))
                .map_err(register)?;
        }
        Ok(())
    }
}
