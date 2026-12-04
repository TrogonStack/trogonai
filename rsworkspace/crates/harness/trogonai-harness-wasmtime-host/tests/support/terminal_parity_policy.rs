//! Counts admitted dispatches while delegating every decision to production policy.
use futures_util::future::BoxFuture;
use std::sync::{Arc, Mutex};
use trogonai_harness_wasmtime_host::{Capability, HostState};
use trogonai_harness_wasmtime_host::{
    HostPolicy, HostToolCallContext, NativeHostPolicy, core, host_mutations, terminal,
};

pub(crate) struct CountingPolicy {
    pub inner: NativeHostPolicy,
    pub calls: Arc<Mutex<Vec<(String, String)>>>,
    /// Every approval a guest asked the host to commit a staged change on.
    pub approvals: Arc<Mutex<Vec<trogonai_harness_contracts::MutationApprover>>>,
    /// Whether the host refuses every approval it is offered, as a host that
    /// commits only on a person's word would refuse a rule's.
    pub refuses_approvals: bool,
}
impl HostPolicy for CountingPolicy {
    fn accepts_mutation_approval(&self, approver: &trogonai_harness_contracts::MutationApprover) -> bool {
        self.approvals.lock().unwrap().push(approver.clone());
        !self.refuses_approvals && self.inner.accepts_mutation_approval(approver)
    }

    fn config_access(&self) -> Result<(), core::trogonstack::trogonai::config_store::ConfigError> {
        self.inner.config_access()
    }

    fn session_access(&self) -> Result<(), core::trogonstack::trogonai::session_store::SessionError> {
        self.inner.session_access()
    }

    fn clipboard_access(&self) -> Result<(), core::trogonstack::trogonai::clipboard::ClipboardError> {
        self.inner.clipboard_access()
    }

    fn clipboard_read(
        &self,
        _current: Option<&str>,
    ) -> Result<Option<String>, core::trogonstack::trogonai::clipboard::ClipboardError> {
        self.inner.clipboard_read(_current)
    }

    fn clipboard_write(
        &self,
        text: String,
    ) -> Result<Option<String>, core::trogonstack::trogonai::clipboard::ClipboardError> {
        self.inner.clipboard_write(text)
    }

    fn list_tools(
        &self,
    ) -> Result<
        Vec<core::trogonstack::trogonai::host_tools::Definition>,
        core::trogonstack::trogonai::host_tools::ToolError,
    > {
        self.inner.list_tools()
    }

    fn requires_mutation_resource(&self, name: &str) -> bool {
        self.inner.requires_mutation_resource(name)
    }

    fn component_mutation_workspace(
        &self,
        request: &core::trogonstack::trogonai::host_tools::ToolCall,
    ) -> Result<host_mutations::MutationWorkspace, core::trogonstack::trogonai::host_tools::ToolError> {
        self.inner.component_mutation_workspace(request)
    }

    fn call_staged_component_mutation(
        &self,
        request: core::trogonstack::trogonai::host_tools::ToolCall,
        context: HostToolCallContext,
        approval: Arc<host_mutations::ComponentMutationApproval>,
    ) -> BoxFuture<
        '_,
        Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>,
    > {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((request.name.clone(), request.id.clone()));
            self.inner
                .call_staged_component_mutation(request, context, approval)
                .await
        })
    }

    fn call_tool(
        &self,
        request: core::trogonstack::trogonai::host_tools::ToolCall,
    ) -> Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>
    {
        self.inner.call_tool(request)
    }

    fn call_tool_admitted(
        &self,
        request: core::trogonstack::trogonai::host_tools::ToolCall,
        context: HostToolCallContext,
    ) -> BoxFuture<
        '_,
        Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>,
    > {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((request.name.clone(), request.id.clone()));
            self.inner.call_tool_admitted(request, context).await
        })
    }

    fn workspace_info(
        &self,
    ) -> Result<
        Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        self.inner.workspace_info()
    }

    fn execute(
        &self,
        command: String,
        timeout_ms: u32,
    ) -> Result<
        core::trogonstack::trogonai::workspace::CommandResult,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        self.inner.execute(command, timeout_ms)
    }

    fn history_access(&self) -> Result<(), core::trogonstack::trogonai::prompt_history::HistoryError> {
        self.inner.history_access()
    }

    fn result_store_access(&self) -> Result<(), core::trogonstack::trogonai::result_store::ResultStoreError> {
        self.inner.result_store_access()
    }

    fn open_url(&self, url: String) -> core::trogonstack::trogonai::url_opener::OpenOutcome {
        self.inner.open_url(url)
    }

    fn terminal_size(
        &self,
    ) -> Result<
        core::trogonstack::trogonai::types::TerminalSize,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    > {
        self.inner.terminal_size()
    }

    fn poll_terminal_input(
        &self,
        timeout_ms: Option<u32>,
    ) -> Result<
        terminal::trogonstack::trogonai::terminal_host::InputReadiness,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    > {
        self.inner.poll_terminal_input(timeout_ms)
    }

    fn set_terminal_title(
        &self,
        title: String,
    ) -> Result<(), terminal::trogonstack::trogonai::terminal_host::TerminalError> {
        self.inner.set_terminal_title(title)
    }

    fn set_terminal_raw_mode(
        &self,
        enabled: bool,
    ) -> Result<(), terminal::trogonstack::trogonai::terminal_host::TerminalError> {
        self.inner.set_terminal_raw_mode(enabled)
    }

    fn cursor_position(
        &self,
    ) -> Result<
        terminal::trogonstack::trogonai::terminal_host::Cursor,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    > {
        self.inner.cursor_position()
    }

    fn query_background(
        &self,
    ) -> Result<
        terminal::trogonstack::trogonai::terminal_host::Background,
        terminal::trogonstack::trogonai::terminal_host::TerminalError,
    > {
        self.inner.query_background()
    }
}

pub(crate) fn state(
    policy: CountingPolicy,
    stores: trogonai_harness_wasmtime_host::HostStores,
    wasi: wasmtime_wasi::WasiCtx,
) -> trogonai_harness_wasmtime_host::HostState {
    let mut state = HostState::with_stores(policy, stores).with_available_capabilities([
        Capability::ToolCatalog,
        Capability::ToolCall,
        Capability::WorkspaceInfo,
        Capability::Terminal,
    ]);
    *wasmtime_wasi::WasiView::ctx(&mut state).ctx = wasi;
    state
}
