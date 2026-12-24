//! Assembling one call's dispatcher and context, from what the turn already
//! knows.

use std::sync::Arc;

use trogonai_harness_agent::tool_contracts::ToolExecutionRequest;
use trogonai_harness_agent::tool_runtime::{ToolCallJournal, ToolMachine};
use trogonai_harness_contracts::tool::{ToolContext, ToolResultStore};
use trogonai_harness_host::Clock;
use trogonai_harness_permissions::gate::RuleGate;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::dispatch::Dispatcher;
use trogonai_harness_types::ToolCall;
use trogonai_harness_workspace::resolve::PathResolver;

use trogonai_harness_host::HttpTransport;

use super::run::AskContext;

/// One call's dispatcher and context, owned rather than borrowed.
///
/// A bare `(Dispatcher, ToolContext)` tuple would say nothing about which
/// half is which, and would have nowhere to hang the builder methods a
/// call's execution still needs to add. This is that value, still open: a
/// [`ToolMachine`] borrows from it once every field is settled.
pub(crate) struct ToolMachineParts {
    dispatcher: Dispatcher,
    context: ToolContext,
    journal: Option<Arc<dyn ToolCallJournal>>,
    turn_source: trogonai_harness_types::TurnSource,
}

impl ToolMachineParts {
    /// The dispatcher half, on its own.
    #[must_use]
    pub(crate) const fn dispatcher(&self) -> &Dispatcher {
        &self.dispatcher
    }

    /// The context half, on its own. See [`Self::dispatcher`].
    #[must_use]
    pub(crate) const fn context(&self) -> &ToolContext {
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
    pub(crate) fn for_child(mut self, root: std::path::PathBuf, registry: trogonai_harness_tooling::Registry) -> Self {
        match self.context.workspace_roots.first_mut() {
            Some(first) => *first = root,
            None => self.context.workspace_roots.push(root),
        }
        self.dispatcher = self.dispatcher.for_registry(registry);
        self
    }

    /// The machine this call runs against, timed by `clock`.
    ///
    /// `dynamic_tools` and `mutations` start absent; a caller with either
    /// adds them before running the call. `journal` is whatever
    /// [`AskContext::tool_machine`] resolved from [`AskContext::journal`] --
    /// `Some` on a live interactive turn, `None` on headless `trogonai-agent ask`.
    #[must_use]
    pub fn machine<'a>(&'a self, clock: &'a dyn Clock) -> ToolMachine<'a> {
        ToolMachine {
            dispatcher: &self.dispatcher,
            context: &self.context,
            clock,
            dynamic_tools: None,
            admission: None,
            directory: None,
            approver: None,
            mutations: None,
            journal: self.journal.as_deref(),
            script_replay: None,
            turn_source: self.turn_source,
            subagent: None,
        }
    }
}

impl<'ctx, T: HttpTransport + Clone + 'static> AskContext<'ctx, T> {
    pub(crate) fn admitted_tool_machine(&self, request: &ToolExecutionRequest<'_>) -> Option<ToolMachineParts> {
        let mut parts = self.tool_machine(&request.call, request.session_grants)?;
        // The call's span goes with it, so a tool that reaches another
        // service can name it as the parent of the work it asks for.
        parts.context.trace_parent = request.trace_parent;
        // A file change authorized for this call is admitted as that call, the
        // way the ACP frontend admits it; judging it again here would refuse it
        // as needing approval, whatever the rules allowed.
        if request
            .authority
            .admits_exact_call(parts.dispatcher.registry(), parts.context.primary_root(), &request.call)
        {
            parts.dispatcher = parts.dispatcher.admitting(&parts.context.session_id, &request.call);
        }
        Some(parts)
    }

    fn tool_rule_gate(&self, grants: &SessionGrants) -> RuleGate {
        RuleGate::new(self.permission_rules.clone())
            .with_resolved_read_projection()
            .with_grants(grants.clone())
            .with_resolver(Arc::new(WorkspaceTargets::new(PathResolver::new(Arc::clone(
                &self.files,
            )))))
    }

    /// The dispatcher and context one call runs against.
    ///
    /// Built per call rather than kept on the context: the registry, the rules and the
    /// workspace roots can all have changed since the last one.
    ///
    /// A `RuleGate` takes its grants at construction, so they arrive here instead of being written afterwards.
    ///
    /// Returns `None` when no session id is known yet: either the turn never
    /// opened a writable session, or a live interactive session was discarded
    /// without caching its id. Callers must treat that as a turn error rather
    /// than aborting the worker thread; `writable` is also temporarily
    /// `None` while [`AskContext::with_writable_session`] awaits session I/O.
    #[must_use]
    pub(crate) fn tool_machine(&self, call: &ToolCall, grants: &SessionGrants) -> Option<ToolMachineParts> {
        // Without a resolver here, `ArgumentTargets` (the gate's default)
        // hard-errors `NeedsPathResolution` on every `Plan::Path` target
        // before any rule, grant or fallback is ever consulted
        // (trogonai_harness_permissions/src/target.rs, trogonai_harness_permissions/src/gate.rs:288-294),
        // silently refusing `read_file`, `file_info`, `open_file`,
        // `create_folder` and `delete_file` no matter what rules a headless
        // run carries. `WorkspaceTargets` is the resolver that can actually
        // walk those paths, and is the same one `assemble_ask_tool_world!`
        // (ask/tool_world.rs) already builds for this turn's pre-admission
        // ladder; this gate needs the matching resolver for the dispatch it
        // actually performs.
        let gate = Arc::new(self.tool_rule_gate(grants));
        let dispatcher = Dispatcher::new(self.deps.tool_registry.clone(), gate).with_cancel_deadline(
            Arc::clone(&self.deps.timer),
            trogonai_harness_tooling::dispatch::DEFAULT_TOOL_CANCEL_DEADLINE,
        );

        let mut workspace_roots = vec![self.workspace_root.clone()];
        workspace_roots.extend(self.cfg.additional_directories.iter().cloned());

        let session_id = self.tool_session_id()?;
        let context = ToolContext {
            cancel: self.deps.cancel.clone(),
            trace_parent: None,
            host: self.deps.host.clone(),
            session_id,
            call_id: call.id.clone(),
            mode: self.permission_mode,
            workspace_roots,
            // `RunDeps.tool_home` is that same read, taken once in `build_native_run_deps` and carried on the context.
            home: self.deps.tool_home.clone(),
            tool_result_store: self.tool_result_store(),
        };

        Some(ToolMachineParts {
            dispatcher,
            context,
            journal: self.journal.clone(),
            turn_source: self.turn_source,
        })
    }

    /// Where this run's session keeps results too large for its transcript.
    ///
    /// `None` when no session is open yet, or when the open one has no hold on what it keeps beside its log. A fresh read is taken from the capability each call rather than cached, the same as [`trogonai_harness_tools::result_store::SessionToolResults`] itself takes a fresh hold per read: a cached path would go stale the moment the session it was read from is replaced.
    fn tool_result_store(&self) -> Option<Arc<dyn ToolResultStore>> {
        let mut writable = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let writable = writable.as_mut()?;
        let display_session_path = writable.child_capability().ok()?.display_session_path().to_owned();
        let session_dir = Arc::clone(writable.store().handle());
        let store: Arc<dyn ToolResultStore> = Arc::new(trogonai_harness_tools::result_store::SessionToolResults::new(
            session_dir,
            display_session_path,
        ));
        Some(store)
    }
}

#[cfg(test)]
mod tests;
