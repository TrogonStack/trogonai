//! The summary a session whose history strategy summarizes makes once a turn
//! has ended near the end of the model's window.

use trogonai_harness_agent::runtime_config::HistoryStrategy;
use trogonai_harness_auth::CatalogAccess;
use trogonai_harness_gateway::capabilities::Capabilities;
use trogonai_harness_gateway::model_catalog::{CatalogLoader, CatalogRequest, CatalogView};
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_host::trace_log;

use crate::prompt_seam::{PromptHandles, TerminalOutcome};
use crate::wire::StopReason;

/// Summarizes the session's older turns when the turn that ended as `ending`
/// sent a last request that reached the window less the strategy's reserve.
///
/// A turn that failed or was cancelled leaves the history alone, and so does
/// a model whose window is not known. A summary that cannot be made, as after
/// a first turn with nothing older to summarize, is traced and the turn's
/// answer stands.
pub(crate) async fn summarize_if_due<T: HttpTransport + Clone + 'static>(
    handles: &PromptHandles<T>,
    ending: &TerminalOutcome,
) {
    let strategy = handles.cfg.history_strategy;
    if !matches!(
        strategy,
        HistoryStrategy::Summarize { .. } | HistoryStrategy::Fallback { .. }
    ) || !ended_whole(ending)
    {
        return;
    }
    let Some(input) = handles.session.context_used.get().input() else {
        return;
    };
    let capabilities = capabilities(handles).await;
    if !strategy.summarizes_after(&capabilities, input) {
        return;
    }
    if let Err(error) = crate::prompt::context_compaction::summarize(handles).await {
        trace_log!(
            handles.host.tracer,
            "context",
            "history not summarized after the turn input_tokens={input} err={error}"
        );
    }
}

/// Whether the turn ran to an end of its own, so its history is whole.
fn ended_whole(ending: &TerminalOutcome) -> bool {
    match ending {
        TerminalOutcome::StopReason(reason) | TerminalOutcome::StopReasonWithUsage(reason, _) => {
            *reason != StopReason::Cancelled
        }
        TerminalOutcome::Response(_) | TerminalOutcome::RpcError(_) => false,
    }
}

/// What the session's model can do, from the connection's catalog, or from
/// the host-held one when the connection's says nothing of the window.
async fn capabilities<T: HttpTransport + Clone + 'static>(handles: &PromptHandles<T>) -> Capabilities {
    let settings = handles.session.settings().clone();
    let known = handles
        .connection
        .borrow()
        .available_capabilities(settings.provider, &settings.model);
    let Some(source) = handles.cfg.model_catalog.clone() else {
        return known;
    };
    if known.context_window().is_some() {
        return known;
    }
    let loader = CatalogLoader::new(source.as_ref());
    let request = CatalogRequest {
        access: CatalogAccess::HostManaged,
        endpoint: &handles.cfg.gateway_models_path,
        view: CatalogView::Full,
    };
    let mut resolver = std::mem::take(&mut handles.connection.borrow_mut().capability_resolver);
    let looked_up = resolver
        .lookup(&loader, &request, handles.host.clock.as_ref(), &settings.model)
        .await;
    handles.connection.borrow_mut().capability_resolver = resolver;
    looked_up.unwrap_or(known)
}
