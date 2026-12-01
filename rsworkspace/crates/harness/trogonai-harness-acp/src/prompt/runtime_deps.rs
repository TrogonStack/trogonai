//! What one turn hands `trogonai-harness-agent`'s context and capability seams, over ACP.

use std::path::Path;

use async_trait::async_trait;
use trogonai_harness_agent::context_contract::{Interactivity, StaticContextInput, TransientContextInput};
use trogonai_harness_agent::runtime_deps::{NoticeSink, ParentTurnDeliveryAck, SurfaceContext};
use trogonai_harness_agent::subagent_adapter::{self, context::turn_acknowledgement};
use trogonai_harness_agent::turn_execution::ParentTurnContext;
use trogonai_harness_gateway::capabilities::{Cancelled, Capabilities, CapabilityResolver};
use trogonai_harness_mcp::model_catalog;
use trogonai_harness_mcp::server_runtime::health_snapshot::{DiscoveryProgress, snapshot_model_catalog};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::parent_delivery_projector::Projector;
use trogonai_harness_types::{Message, ModelId};
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::prompt::context::AcpContext;
use crate::prompt::mcp_runtime_adapter::RuleRevocation;
use crate::prompt_seam::PromptHandles;

/// A connection that has not resolved a project context yet, or that gathers
/// none, shows the model nothing; `TurnProjectContext` in
/// `prompt/project_context.rs` states the same rule for a turn that just
/// finished a gather. This reads the two fields the connection already holds
/// rather than building one, because nothing here owns a gather to hand it.
fn static_project_context<Transport>(handles: &PromptHandles<Transport>) -> String {
    let connection = handles.connection.borrow();
    if connection.context_enabled {
        connection.context_snapshot.model_visible_text().to_owned()
    } else {
        String::new()
    }
}

/// [`crate::session_mcp::SessionMcp::lock`] takes the runtime for the length of this call, and
/// [`crate::session_mcp::McpGuard::watched`] pairs its servers with their subscriptions for the
/// one call `snapshot_model_catalog` needs them for; the lease hands the servers back to the
/// runtime when it drops at the end of this function, the same borrow-and-return this crate's
/// `mcp_bridge` module already uses for every other call that needs `&mut [WatchedServer]`
/// rather than `&[McpServer]`.
async fn model_catalog_snapshot<Transport>(handles: &PromptHandles<Transport>) -> model_catalog::Snapshot {
    let permission_rules = handles.session.settings.borrow().permission_rules.clone();
    let hidden = crate::prompt_hooks::hidden_tool_names(&handles.session);
    let revoked = RuleRevocation {
        rules: &permission_rules,
        hidden: &hidden,
    };
    let mut guard = handles.session.mcp.lock().await;
    let Some(live) = guard.live() else {
        return model_catalog::Snapshot::default();
    };
    let progress = DiscoveryProgress {
        discovery: live.runtime.discovery,
        deferred: live.runtime.deferred_discovery,
    };
    let watched = guard.watched().expect("live checked above, guard still held");
    snapshot_model_catalog(&watched, progress, false, &revoked)
}

fn parent_session_host<Transport>(handles: &PromptHandles<Transport>) -> SessionHost<'_> {
    SessionHost {
        clock: &handles.host.clock,
        timer: handles.host.timer.as_ref(),
        entropy: handles.host.entropy.as_ref(),
        cancel: &handles.host.cancel,
        tracer: &handles.host.tracer,
    }
}

#[async_trait(?Send)]
impl<Transport> SurfaceContext for AcpContext<Transport> {
    fn return_unadmitted_context(&self, messages: &[Message]) {
        if messages.iter().any(|message| matches!(message, Message::ContextNote { note } if matches!(note.kind, trogonai_harness_types::context_note::ContextNoteKind::StaleShellHandles))) {
            self.handles().session.runtime.borrow_mut().return_stale_shell_warning(true);
        }
    }

    async fn append_fixed(&self, messages: &mut Vec<Message>) {
        let handles = self.handles();
        let project_context = static_project_context(handles);
        let delivery = {
            let connection = handles.connection.borrow();
            connection
                .context_enabled
                .then_some(connection.context_snapshot.delivery)
                .flatten()
        };
        let input = StaticContextInput {
            project_context: &project_context,
            delivery,
        };
        if let Err(error) = handles.cfg.context_registry.append_default_static(&input, messages) {
            self.push_context(&format!("[context] {error}")).await;
        }

        // The live runtime's snapshot already lists every configured server,
        // connected or not, so it alone says whether this session has any.
        let snapshot = model_catalog_snapshot(handles).await;
        let (tells, change) = {
            let mut baseline = handles.session.mcp_availability.borrow_mut();
            let tells = baseline.tells_about(&snapshot, false);
            (tells, baseline.observe(&snapshot))
        };
        if !tells {
            return;
        }
        let section = model_catalog::render(&snapshot);
        if !section.text.is_empty() {
            messages.push(Message::system(section.text));
        }
        if let Some(change) = change {
            messages.push(Message::system(change));
        }
        if let Some(notice) = section.notice {
            self.push_context(&notice).await;
        }
    }

    async fn append_current(&self, messages: &mut Vec<Message>) {
        let handles = self.handles();
        let workspace_root = handles
            .workspace_root
            .as_ref()
            .map_or_else(|| Path::new(""), WorkspaceRoot::as_path);
        let access_scope = handles
            .workspace_root
            .clone()
            .map(|root| handles.workspace_access.scope(root));
        let history = handles.session.runtime.borrow().snapshot_history();
        let input = TransientContextInput {
            workspace_root,
            host_workspace: None,
            access_scope: access_scope.as_ref(),
            interactivity: Interactivity::Noninteractive,
            permission_mode: self.captured().permission_mode,
            tracker: None,
            history: &history,
            stale_shell_handles: handles.session.runtime.borrow_mut().take_stale_shell_warning(),
        };
        handles
            .cfg
            .context_registry
            .append_default_transient(&input, messages)
            .await;
    }
}

impl<Transport> CapabilityResolver for AcpContext<Transport> {
    fn available(&self, model: &ModelId) -> Capabilities {
        let provider = self.handles().session.settings().provider;
        self.handles()
            .connection
            .borrow()
            .available_capabilities(provider, model)
    }

    fn resolve(&self, model: &ModelId) -> Result<Capabilities, Cancelled> {
        let connection = self.handles().connection.borrow();
        if let Some(bundle) = trogonai_harness_agent::configured_route::bundle(
            self.handles().session.settings().provider,
            &connection.configured_providers,
        ) {
            return Ok(bundle.lookup_capabilities(model.as_str()));
        }
        self.handles().connection.borrow().capability_resolver.resolve(model)
    }
}

#[async_trait(?Send)]
impl<Transport> ParentTurnContext for AcpContext<Transport> {
    /// Clones the store handle out of the connection's `RefCell` rather than
    /// borrowing it across [`Projector::prepare`]'s await, for the same
    /// reason [`AcpContext::acknowledge_parent_turn_context`] does:
    /// [`trogonai_harness_session::store::SessionStore`] is cheap to clone, and a borrow
    /// handed to an awaited call has to stay live for the whole call
    /// regardless of what that call actually reaches.
    async fn prepare(&self) -> Option<trogonai_harness_agent::runtime_deps::PreparedParentTurnContext> {
        let handles = self.handles();
        let sessions = handles.connection.borrow().subagent_store.clone()?;
        let host = parent_session_host(handles);
        let prepared = Projector::new(&sessions)
            .prepare(&host, &handles.session.session_id)
            .await?;
        Some(subagent_adapter::parent_turn_context(&prepared))
    }
}

impl<Transport> AcpContext<Transport> {
    /// Clones the store handle out of the connection's `RefCell` rather than
    /// borrowing it across [`Projector::acknowledge`]'s await:
    /// [`trogonai_harness_session::store::SessionStore`] is cheap to clone, and a borrow
    /// handed to an awaited call has to stay live for the whole call
    /// regardless of what that call actually reaches.
    pub async fn acknowledge_parent_turn_context(&self, acknowledgements: &[ParentTurnDeliveryAck]) {
        let handles = self.handles();
        let Some(sessions) = handles.connection.borrow().subagent_store.clone() else {
            return;
        };
        let host = parent_session_host(handles);
        let acknowledgements: Vec<_> = acknowledgements.iter().filter_map(turn_acknowledgement).collect();
        Projector::new(&sessions).acknowledge(&host, &acknowledgements).await;
    }
}

#[cfg(test)]
mod tests;
