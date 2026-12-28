//! Assembling one call's dispatcher and context, from what the turn already
//! knows.

use std::sync::Arc;

use trogonai_harness_agent::tool_contracts::ToolExecutionRequest;
use trogonai_harness_agent::tool_runtime::{ToolCallJournal, ToolMachine};
use trogonai_harness_contracts::tool::{ToolContext, ToolResultStore};
use trogonai_harness_host::Clock;
use trogonai_harness_mcp::runtime::{DynamicToolAdmission, DynamicToolCaller, DynamicToolDirectory};
use trogonai_harness_permissions::gate::RuleGate;
use trogonai_harness_tooling::dispatch::Dispatcher;
use trogonai_harness_types::ToolCall;

use crate::prompt::context::AcpContext;

/// One call's dispatcher and context, owned rather than borrowed.
///
/// A bare `(Dispatcher, ToolContext)` tuple would say nothing about which
/// half is which, and would have nowhere to hang the builder methods a call's
/// execution still needs to add. This is that value, still open: a
/// [`ToolMachine`] borrows from it once every field is settled.
pub struct ToolMachineParts {
    dispatcher: Dispatcher,
    context: ToolContext,
    dynamic_tools: Option<Arc<dyn DynamicToolCaller>>,
    admission: Option<Arc<dyn DynamicToolAdmission>>,
    directory: Option<Arc<dyn DynamicToolDirectory>>,
    journal: Arc<dyn ToolCallJournal>,
    /// The session's portable journal, when one is attached, for a code-mode
    /// program to record its run in.
    script_replay: Option<crate::session_journal::SessionJournal>,
    /// Where the turn's number came from; see [`ToolMachine::turn_source`].
    turn_source: trogonai_harness_types::TurnSource,
}

impl ToolMachineParts {
    /// The dispatcher half, on its own.
    ///
    /// For a caller that assembles its own bundle around it rather than
    /// going through [`Self::machine`] -- [`crate::prompt::subagent_child`]
    /// hands both halves separately to
    /// [`trogonai_harness_agent::subagent_adapter::context::ToolWorld`], which keeps them
    /// as two fields rather than one borrowed [`ToolMachine`].
    #[must_use]
    pub const fn dispatcher(&self) -> &Dispatcher {
        &self.dispatcher
    }

    /// The context half, on its own. See [`Self::dispatcher`].
    #[must_use]
    pub const fn context(&self) -> &ToolContext {
        &self.context
    }

    /// The same parts for a child agent, under the same gate: `root` becomes
    /// the first workspace root, which is where relative paths resolve and
    /// commands run, and calls dispatch over `registry`, whose root-bound tools
    /// were rebuilt for that root.
    ///
    /// A child agent's tools are rooted at its own session's workspace: its
    /// parent's for a child that shares the checkout, its own worktree for
    /// one that is isolated. The other configured directories stay as they
    /// are.
    #[must_use]
    pub fn for_child(mut self, root: std::path::PathBuf, registry: trogonai_harness_tooling::Registry) -> Self {
        match self.context.workspace_roots.first_mut() {
            Some(first) => *first = root,
            None => self.context.workspace_roots.push(root),
        }
        self.dispatcher = self.dispatcher.for_registry(registry);
        self
    }

    /// The session's diagnostics ring, for a caller that assembles its own
    /// bundle rather than going through [`Self::machine`]. See
    /// [`Self::dispatcher`].
    #[must_use]
    pub fn journal(&self) -> &dyn ToolCallJournal {
        &*self.journal
    }

    /// The machine this call runs against, timed by `clock`.
    ///
    /// `mutations` starts absent; a caller with it adds it before running the call. Dynamic MCP
    /// tools are whatever [`Self::with_dynamic_tools`] installed.
    #[must_use]
    pub fn machine<'a>(&'a self, clock: &'a dyn Clock) -> ToolMachine<'a> {
        ToolMachine {
            dispatcher: &self.dispatcher,
            context: &self.context,
            clock,
            dynamic_tools: self.dynamic_tools.as_ref(),
            admission: self.admission.as_deref(),
            directory: self.directory.as_deref(),
            approver: None,
            mutations: None,
            journal: Some(&*self.journal),
            script_replay: self
                .script_replay
                .as_ref()
                .map(|journal| journal as &dyn trogonai_harness_agent::script_run::ScriptReplayJournal),
            turn_source: self.turn_source,
            subagent: None,
        }
    }

    /// The same parts, with `caller` as the session's live MCP dispatch.
    #[must_use]
    pub fn with_dynamic_tools(mut self, caller: Arc<dyn DynamicToolCaller>) -> Self {
        self.dynamic_tools = Some(caller);
        self
    }
}

impl<Transport> AcpContext<Transport> {
    pub(crate) fn admitted_tool_machine(&self, request: &ToolExecutionRequest<'_>) -> ToolMachineParts {
        let mut parts = self.tool_machine(&request.call);
        // The call's span goes with it, so a tool that reaches another
        // service can name it as the parent of the work it asks for.
        parts.context.trace_parent = request.trace_parent;
        if serde_json::from_str::<serde_json::Value>(&request.call.arguments_json).is_ok()
            && request.authority.admits_exact_call(
                parts.dispatcher.registry(),
                parts.context.primary_root(),
                &request.call,
            )
        {
            // A once-only admission belongs to this call, never the session's grants.
            let rules = RuleGate::new(self.handles().session.settings().permission_rules.clone())
                .with_resolved_read_projection()
                .with_grants(request.session_grants.clone());
            parts.dispatcher = parts
                .dispatcher
                .with_gate(Arc::new(rules))
                .admitting(self.session_id(), &request.call);
        }
        if let Some((store, claim)) = self.handles().session.journal.worker_authority() {
            parts.dispatcher = parts.dispatcher.with_worker_claim_wait(
                store,
                claim,
                trogonai_harness_host::claim_guard::ClaimWait {
                    clock: self.handles().host.clock.clone(),
                    timer: self.handles().host.timer.clone(),
                    cancel: self.handles().session.cancel_token.clone(),
                },
            );
        }
        parts
    }

    /// The dispatcher and context one call runs against.
    #[must_use]
    pub fn tool_machine(&self, call: &ToolCall) -> ToolMachineParts {
        let handles = self.handles();
        let settings = handles.session.settings.borrow();

        let gate = Arc::new(
            RuleGate::new(settings.permission_rules.clone())
                .with_resolved_read_projection()
                .with_grants(settings.session_grants.clone()),
        );
        let mut dispatcher = Dispatcher::new(
            self.active_registry
                .as_ref()
                .unwrap_or_else(|| handles.cfg.active_tools())
                .clone(),
            gate,
        );
        if handles.connection.borrow().hosted.is_some() {
            dispatcher = dispatcher.with_limit(settings.max_tool_result_bytes);
        }
        dispatcher = dispatcher.with_cancel_deadline(handles.host.timer.clone(), handles.cfg.tool_cancel_deadline);
        if let Some((store, claim)) = handles.session.journal.worker_authority() {
            dispatcher = dispatcher.with_worker_claim_wait(
                store,
                claim,
                trogonai_harness_host::claim_guard::ClaimWait {
                    clock: handles.host.clock.clone(),
                    timer: handles.host.timer.clone(),
                    cancel: handles.session.cancel_token.clone(),
                },
            );
        }

        let mut workspace_roots = vec![settings.workspace_root.as_path().to_path_buf()];
        workspace_roots.extend(handles.cfg.additional_directories.iter().cloned());

        let context = ToolContext {
            cancel: handles.session.cancel_token.clone(),
            trace_parent: None,
            host: handles.host.tool_host(),
            session_id: self.session_id().clone(),
            call_id: call.id.clone(),
            // Snapshotting the mode at turn start prevents a mid-turn session/set_mode
            // request from changing the authority of work already in progress.
            mode: self.captured().permission_mode,
            workspace_roots,
            home: handles.host.home.as_ref().and_then(|home| home.actual_home.clone()),
            tool_result_store: Self::tool_result_store(
                &handles.session.log,
                (handles.cfg.composed_tools_only
                    && dispatcher
                        .registry()
                        .get(&call.name)
                        .is_some_and(|tool| tool.uses_shell_session()))
                .then_some(&settings),
            ),
        };

        let (dynamic_tools, mut admission, mut directory) =
            handles.mcp_broker.as_ref().map_or((None, None, None), |broker| {
                (
                    Some(broker.clone() as Arc<dyn DynamicToolCaller>),
                    Some(broker.clone() as Arc<dyn DynamicToolAdmission>),
                    Some(broker.clone() as Arc<dyn DynamicToolDirectory>),
                )
            });
        if admission.is_none() {
            admission = self.native_mcp_admission.clone();
        }
        if directory.is_none() {
            directory = self.native_mcp_directory.clone();
        }

        ToolMachineParts {
            dispatcher,
            context,
            dynamic_tools,
            admission,
            directory,
            journal: Arc::clone(&handles.session.diagnostics) as Arc<dyn ToolCallJournal>,
            script_replay: handles
                .session
                .journal
                .is_attached()
                .then(|| handles.session.journal.clone()),
            turn_source: self.turn_source(),
        }
    }

    /// Where this call's session keeps results too large for its transcript.
    ///
    /// `None` when the session has no writable log to build a capability
    /// from, and `None` too when a commit currently holds that log: this
    /// must stay synchronous, the same reason [`Self::tool_machine`] itself
    /// does, so it takes the log with [`crate::active_session::SessionLog::try_lock`]
    /// rather than waiting on the async lock a commit awaits while holding.
    /// A fresh read is taken from the capability each call, the same as
    /// [`trogonai_harness_tools::result_store::SessionToolResults`] itself takes a fresh
    /// hold per read: a cached path would go stale the moment the session it
    /// was read from is replaced.
    fn tool_result_store(
        log: &crate::active_session::SessionLog,
        shell: Option<&crate::active_session::SessionSettings>,
    ) -> Option<Arc<dyn ToolResultStore>> {
        let mut writable = log.try_lock()?;
        let writable = writable.as_mut()?;
        let display_session_path = writable.child_capability().ok()?.display_session_path().to_owned();
        let session_dir = Arc::clone(writable.store().handle());
        let mut store =
            trogonai_harness_tools::result_store::SessionToolResults::new(session_dir, display_session_path);
        if let Some(settings) = shell {
            store = store.with_shell_session(
                settings.provider.label(),
                settings.model.as_str(),
                settings.effort.gateway_value(),
            );
        }
        Some(Arc::new(store))
    }
}

#[cfg(test)]
mod tests;
