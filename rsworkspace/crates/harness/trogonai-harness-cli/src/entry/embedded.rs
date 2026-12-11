//! What a program that composes its own launch takes from this binary.
//!
//! A harness style builds its own [`LaunchConfig`] in code, but it runs
//! against the same profile, settings, credentials and session store
//! `trogonai-agent acp` does. [`EntryDeps::embedded_launch`] hands over the
//! production gateway and secret store to build that launch on, and
//! [`EntryDeps::open_embedded_session`] opens one session over the native
//! host, so the provider, model and credential still come from the person's
//! existing configuration when the session initializes.
//! [`EntryDeps::reopen_embedded_session`] loads one this store already holds.

use std::path::PathBuf;
use std::rc::Rc;

use trogonai_harness_acp::embedding::{ModelPreferences, SessionRuntime};
use trogonai_harness_acp::jsonrpc::FrameSink;
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_acp::server::ServerState;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_gateway::{ChatUrl, GatewayProvider};
use trogonai_harness_host::SecretStore;
use trogonai_harness_session::log::SessionOpenError;
use trogonai_harness_types::{ModelId, SessionId};

use super::{EntryConfigKind, EntryDeps, ProfileSeams, gateway_pool};

/// The HTTP transport this binary's sessions send requests through.
pub type Transport = crate::http_capture::ObservedHttpTransport;

/// The production pieces a composed launch is built on.
pub struct EmbeddedLaunch {
    /// The model a session runs when the configuration names none.
    pub default_model: ModelId,
    /// How many times a failed gateway request is retried.
    pub retry_count: usize,
    /// The gateway's chat endpoint.
    pub chat_url: ChatUrl,
    /// Where the gateway lists its models.
    pub models_path: &'static str,
    /// The gateway provider, reading [`Self::credential`].
    pub gateway: GatewayProvider<Transport>,
    /// The profile's secret store.
    pub secrets: Box<dyn SecretStore>,
    /// The credential the session resolves when it initializes. Pass it to
    /// [`EntryDeps::open_embedded_session`] with the launch built from this.
    pub credential: ResolvedCredential,
    /// The directory the process started in, as session roots spell it.
    pub workspace: PathBuf,
}

/// Why an embedded session did not open.
#[derive(Debug, thiserror::Error)]
pub enum EmbeddedSessionError {
    /// The profile's session store could not be opened.
    #[error("the session store did not open: {0}")]
    Store(#[from] SessionOpenError),
    /// The session refused to start, for a missing credential among others.
    #[error("the session did not start: {0}")]
    Start(String),
}

impl EntryDeps {
    /// The production gateway, secret store and workspace, for a launch the
    /// caller composes itself.
    #[must_use]
    pub fn embedded_launch(&self) -> EmbeddedLaunch {
        let defaults = EntryConfigKind::Full.gateway();
        let credential = ResolvedCredential::unresolved();
        let gateway = gateway_pool::GatewayPoolHandle::install(
            self.machine.environment.as_ref(),
            defaults.gateway_chat_url.as_str(),
            credential.clone(),
            None,
            self.machine.environment.var("TROGONAI_AGENT_BENCH").is_none(),
        )
        .provider()
        .clone();
        EmbeddedLaunch {
            default_model: defaults.default_model,
            retry_count: defaults.gateway_retry_count,
            chat_url: defaults.gateway_chat_url,
            models_path: defaults.models_path,
            gateway,
            secrets: ProfileSeams::boxed_secret_store(&self.machine, &self.profile.store),
            credential,
            workspace: std::fs::canonicalize(&self.machine.working_directory)
                .unwrap_or_else(|_| self.machine.working_directory.clone()),
        }
    }

    /// Opens the profile's session store for one session that runs `cfg` over
    /// this binary's native host, the way `trogonai-agent acp` opens one, and
    /// returns the future that starts the session.
    ///
    /// Opening the store waits on the file system before anything else runs,
    /// so call this outside any executor and await what it returns inside one.
    ///
    /// # Errors
    /// Returns the session store failing to open here, and anything that
    /// stops the session from initializing, a missing credential among them,
    /// from the future.
    pub fn open_embedded_session(
        &self,
        cfg: LaunchConfig<Transport>,
        credential: ResolvedCredential,
    ) -> Result<
        impl Future<Output = Result<SessionRuntime<Transport>, EmbeddedSessionError>> + use<>,
        EmbeddedSessionError,
    > {
        let backend = self.native_session_backend(None)?;
        let host = self.server_host(&credential);
        let state = ServerState::new_with_resolved_credential(cfg, Box::new(NoPeer), host, credential);
        Ok(async move {
            SessionRuntime::open(state, backend, Rc::new(AcpPromptHandler))
                .await
                .map_err(EmbeddedSessionError::Start)
        })
    }

    /// Opens the profile's session store for the session `id` names, which
    /// it already holds, and returns the future that loads it to run `cfg`
    /// the way `session/load` does. The session keeps the model it recorded;
    /// loading it starts no turn.
    ///
    /// Opening the store waits on the file system before anything else runs,
    /// so call this outside any executor and await what it returns inside one.
    ///
    /// # Errors
    /// Returns the session store failing to open here, and anything that
    /// stops the session from loading, a session the store does not hold
    /// among them, from the future.
    pub fn reopen_embedded_session(
        &self,
        cfg: LaunchConfig<Transport>,
        credential: ResolvedCredential,
        id: &SessionId,
    ) -> Result<
        impl Future<Output = Result<SessionRuntime<Transport>, EmbeddedSessionError>> + use<>,
        EmbeddedSessionError,
    > {
        let backend = self.native_session_backend(None)?;
        let host = self.server_host(&credential);
        let state = ServerState::new_with_resolved_credential(cfg, Box::new(NoPeer), host, credential);
        let id = id.clone();
        Ok(async move {
            SessionRuntime::load_with_preferences(
                state,
                backend,
                Rc::new(AcpPromptHandler),
                &id,
                &ModelPreferences::default(),
            )
            .await
            .map_err(EmbeddedSessionError::Start)
        })
    }
}

/// An embedded session has no ACP peer: the runtime replaces this sink with
/// its own before any frame is written.
struct NoPeer;

impl FrameSink for NoPeer {
    fn send(&mut self, _frame: &str) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
