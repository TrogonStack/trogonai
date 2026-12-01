//! Background session title generation for headless `trogonai-agent ask`.

use std::sync::Arc;
use std::thread::{self, JoinHandle};

use trogonai_harness_agent::attempt_loop::TurnProviders;
use trogonai_harness_contracts::provider::StreamProvider;
use trogonai_harness_host::{CancelToken, HttpTransport};
use trogonai_harness_session::title_generation::{Outcome, Request, install_generated_title, prompt_excerpt, run};
use trogonai_harness_session::{DisplayMetadata, NativeWritableSession};
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::{ModelId, ProviderId};

use super::run::AskContext;

/// One background title generation call.
pub(crate) struct AskTitleTask {
    session_id: String,
    worker: JoinHandle<Option<String>>,
}

/// Starts background title generation for a fresh saved session when every prerequisite is
/// satisfied.
#[must_use]
pub(crate) fn maybe_start_ask_title_task<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    setting_enabled: bool,
    prompt: &str,
    fresh_session: bool,
) -> Option<AskTitleTask> {
    if cfg!(test) {
        return None;
    }
    #[cfg(target_os = "wasi")]
    {
        let _ = (ctx, setting_enabled, prompt, fresh_session);
        return None;
    }
    #[cfg(not(target_os = "wasi"))]
    {
        maybe_start_ask_title_task_native(ctx, setting_enabled, prompt, fresh_session)
    }
}

#[cfg(not(target_os = "wasi"))]
fn maybe_start_ask_title_task_native<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    setting_enabled: bool,
    prompt: &str,
    fresh_session: bool,
) -> Option<AskTitleTask> {
    if !setting_enabled || !fresh_session {
        return None;
    }
    if ctx
        .session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .history_len()
        != 0
    {
        return None;
    }
    let writable = ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let session_id = writable.as_ref()?.active_id().as_str().to_owned();
    drop(writable);

    let excerpt = prompt_excerpt(prompt)?;
    if ctx.credential_source != Some(CredentialSource::HostManaged) && ctx.api_key.is_empty() {
        return None;
    }
    let title_model = title_model(ctx.provider, &ctx.model)?;
    // The title goes to the provider the session runs on, with that
    // provider's own credential. The launch gateway provider reads whatever
    // credential is active, so it is used only when the session is on the
    // hosted gateway; anywhere else it would hand another provider's key to
    // the gateway along with the prompt.
    let mut provider: Arc<dyn StreamProvider> = match ctx.provider {
        ProviderId::Gateway => Arc::new(ctx.cfg.gateway_provider.clone()),
        ProviderId::Codex | ProviderId::Grok | ProviderId::Configured(_) => {
            ctx.provider_credential().ok()?;
            ctx.serving()
        }
    };
    // The title is a model call of its own; a session that keeps a call
    // journal counts it with the rest.
    if let Some(journal) = &ctx.network_journal {
        provider = Arc::new(trogonai_harness_agent::journaled_provider::JournaledProvider::new(
            provider,
            Arc::clone(journal),
            Arc::clone(&ctx.clock),
            trogonai_harness_gateway::ModelPurpose::Title,
        ));
    }

    spawn_title_task(provider, session_id, title_model, excerpt.to_owned())
}

/// The model a session on `provider` is titled with: each built-in route's
/// own fast title model, or, on a configured provider, the session's model,
/// since that is the one model the provider is known to serve.
fn title_model(provider: ProviderId, session_model: &str) -> Option<ModelId> {
    let model = match provider {
        ProviderId::Gateway => trogonai_harness_gateway::TITLE_MODEL,
        ProviderId::Codex => trogonai_harness_gateway::CODEX_TITLE_MODEL,
        ProviderId::Grok => trogonai_harness_gateway::GROK_TITLE_MODEL,
        ProviderId::Configured(_) => session_model,
    };
    ModelId::new(model).ok()
}

/// Joins a bounded title task and installs the generated title unless the
/// session already carries a user-set title.
// The CLI runtime is single-threaded and owns the writable session through this task.
#[allow(clippy::await_holding_lock, clippy::await_holding_refcell_ref)]
pub(crate) async fn complete_ask_title_task<T: HttpTransport + Clone + 'static>(
    ctx: &mut AskContext<'_, T>,
    task: Option<AskTitleTask>,
) {
    let Some(task) = task else {
        return;
    };
    let Ok(Some(title)) = task.worker.join() else {
        return;
    };
    let history = ctx
        .session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .snapshot_history();
    let mut writable = ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(writable) = writable.as_mut() else {
        return;
    };
    if writable.active_id().as_str() != task.session_id {
        return;
    }
    match writable {
        NativeWritableSession::Conversation(loaded) => {
            let _ = install_generated_title(loaded, &history, &title).await;
        }
        NativeWritableSession::EventLog(loaded) => {
            let derived = DisplayMetadata::derive_from_history(&history);
            let Ok(persisted) = DisplayMetadata::read_sidecar_or_fallback(loaded.store()).await else {
                return;
            };
            if persisted.is_present() && (!derived.is_present() || persisted.title() != derived.title()) {
                return;
            }
            let replacement = DisplayMetadata::Present {
                title,
                preview: derived.preview().map(str::to_owned),
                origin_workspace_root: derived.origin_workspace_root().map(str::to_owned),
            };
            let _ = replacement.write_sidecar(loaded.store()).await;
        }
    }
}

fn spawn_title_task(
    provider: Arc<dyn StreamProvider>,
    session_id: String,
    model: ModelId,
    excerpt: String,
) -> Option<AskTitleTask> {
    let worker = thread::Builder::new()
        .name("trogonai-ask-session-title".to_owned())
        .spawn(move || {
            let cancel = CancelToken::new();
            match futures_executor::block_on(run(Request::new(provider.as_ref(), model, &excerpt, &cancel))) {
                Outcome::Generated(title) => Some(title),
                Outcome::Unavailable(_) => None,
            }
        })
        .ok()?;
    Some(AskTitleTask { session_id, worker })
}

#[cfg(test)]
mod tests;
