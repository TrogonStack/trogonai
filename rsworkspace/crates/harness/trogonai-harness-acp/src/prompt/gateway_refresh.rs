//! Renewing the gateway credential a turn sends.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_agent::runtime_deps::GatewayCredentialRefresher;
use trogonai_harness_auth::{
    CredentialError, CredentialRefreshMode, CredentialResolver, NoOAuthTransport, SelectedCredential,
    SessionStore as AuthSessionStore, skip_redundant_request_path_reload, source_refreshable,
};
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_types::{Credential, CredentialSource, UnixMillis};

use crate::prompt::context::AcpContext;
use crate::prompt::handle_prompt::SharedTurn;
use crate::prompt_seam::PromptHandles;
use crate::server::{CredentialPublicationError, CredentialRefreshError};

fn map_refresh_error(error: CredentialRefreshError) -> CredentialError {
    match error {
        CredentialRefreshError::Auth(auth) => auth,
        CredentialRefreshError::Publication(_) | CredentialRefreshError::ChatGptAccountChanged => {
            CredentialError::StorageUnavailable
        }
    }
}

#[async_trait(?Send)]
impl<Transport: HttpTransport> GatewayCredentialRefresher for SharedTurn<Transport> {
    // ACP runs this shared turn on the single-threaded session runtime.
    #[allow(clippy::await_holding_refcell_ref)]
    async fn refresh(
        &self,
        source: CredentialSource,
        mode: CredentialRefreshMode,
    ) -> Result<Option<Credential>, CredentialError> {
        self.shared()
            .borrow()
            .refresh_gateway_credential(source, mode, None)
            .await
            .map_err(map_refresh_error)
    }
}

impl<Transport: HttpTransport> AcpContext<Transport> {
    /// Renews the credential this source stands for when the session can.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialRefreshError`] when renewal or publication fails.
    pub async fn refresh_gateway_credential(
        &self,
        source: CredentialSource,
        mode: CredentialRefreshMode,
        expected_account_id: Option<&str>,
    ) -> Result<Option<Credential>, CredentialRefreshError> {
        refresh_gateway_credential_for_handles(self.handles(), source, mode, expected_account_id).await
    }
}

/// Renews and publishes a credential through one turn's handles.
///
/// # Errors
///
/// Returns [`CredentialRefreshError`] when renewal or publication fails.
pub async fn refresh_gateway_credential_for_handles<Transport: HttpTransport>(
    handles: &PromptHandles<Transport>,
    source: CredentialSource,
    mode: CredentialRefreshMode,
    expected_account_id: Option<&str>,
) -> Result<Option<Credential>, CredentialRefreshError> {
    if !source_refreshable(source) {
        return Ok(None);
    }
    let now = UnixMillis::from_system_time(handles.host.clock.now()).unwrap_or(UnixMillis::new(0));
    if skip_redundant_request_path_reload(mode, source, now, handles.host.tracer.as_ref()) {
        return Ok(None);
    }
    let Some(home) = handles.host.home.as_ref() else {
        return Ok(None);
    };
    let sessions = AuthSessionStore::new(
        home.store.clone(),
        Arc::clone(&handles.host.clock),
        Arc::clone(&handles.host.timer),
    );
    let resolver = CredentialResolver::new(
        &sessions,
        handles.cfg.secret_store.as_ref(),
        &NoOAuthTransport,
        handles.host.environment.as_ref(),
        handles.host.clock.as_ref(),
    );
    let refreshed = match source {
        CredentialSource::TrogonaiLogin => match mode {
            CredentialRefreshMode::IfNeeded => resolver.load_trogonai_login_credential(&handles.host.cancel).await?,
            CredentialRefreshMode::Force => resolver.refresh_trogonai_login_credential(&handles.host.cancel).await?,
        },
        CredentialSource::ChatgptSubscription => match mode {
            CredentialRefreshMode::IfNeeded => resolver.load_chatgpt_credential(&handles.host.cancel).await?,
            CredentialRefreshMode::Force => resolver.refresh_chatgpt_credential(&handles.host.cancel).await?,
        },
        CredentialSource::GrokSubscription => match mode {
            CredentialRefreshMode::IfNeeded => resolver.load_grok_credential(&handles.host.cancel).await?,
            CredentialRefreshMode::Force => resolver.refresh_grok_credential(&handles.host.cancel).await?,
        },
        _ => None,
    };
    let Some(refreshed) = refreshed else {
        return Ok(None);
    };
    if let Some(expected) = expected_account_id {
        let actual = refreshed
            .account_id()
            .ok_or(CredentialRefreshError::ChatGptAccountChanged)?;
        if expected != actual {
            return Err(CredentialRefreshError::ChatGptAccountChanged);
        }
    }
    publish_refreshed_credential_for_handles(handles, &refreshed, expected_account_id)?;
    Ok(Some(refreshed.token.clone()))
}

fn publish_refreshed_credential_for_handles<Transport>(
    handles: &PromptHandles<Transport>,
    refreshed: &SelectedCredential,
    expected_account_id: Option<&str>,
) -> Result<(), CredentialRefreshError> {
    let expected_team = if refreshed.source == CredentialSource::TrogonaiLogin {
        handles.connection.borrow().gateway_team.clone()
    } else {
        None
    };
    let connection = handles.connection.borrow_mut();
    if connection.credential_source != Some(refreshed.source) {
        return Err(CredentialPublicationError::AuthorityChanged.into());
    }
    if let Some(expected) = expected_account_id {
        let refreshed_account = refreshed
            .account_id()
            .ok_or(CredentialPublicationError::ChatGptAccountChanged)?;
        let state_account = connection
            .account_id
            .as_deref()
            .ok_or(CredentialPublicationError::ChatGptAccountChanged)?;
        if expected != refreshed_account || expected != state_account {
            return Err(CredentialPublicationError::ChatGptAccountChanged.into());
        }
    }
    if let Some(expected) = expected_team.as_deref() {
        let refreshed_team = refreshed
            .gateway_team()
            .ok_or(CredentialPublicationError::AuthorityChanged)?;
        let state_team = connection
            .gateway_team
            .as_deref()
            .ok_or(CredentialPublicationError::AuthorityChanged)?;
        if expected != refreshed_team || expected != state_team {
            return Err(CredentialPublicationError::AuthorityChanged.into());
        }
    }
    drop(connection);

    let settings = handles.session.settings();
    if settings.credential_source != Some(refreshed.source) {
        return Err(CredentialPublicationError::AuthorityChanged.into());
    }
    if let Some(expected) = expected_account_id {
        let active_account = settings
            .account_id
            .as_deref()
            .ok_or(CredentialPublicationError::ChatGptAccountChanged)?;
        if expected != active_account {
            return Err(CredentialPublicationError::ChatGptAccountChanged.into());
        }
    }

    adopt_credential_on_handles(handles, refreshed.clone());
    Ok(())
}

fn adopt_credential_on_handles<Transport>(handles: &PromptHandles<Transport>, mut credential: SelectedCredential) {
    let refresh_after_ms = credential.refresh_after.map(UnixMillis::as_millis);
    let account_id = credential.account_id.take();
    let gateway_team = credential.team_id.take().or(credential.team_slug.take());
    let api_key = credential.token.clone();
    let credential_source = credential.source;

    {
        let mut connection = handles.connection.borrow_mut();
        connection
            .resolved_credential
            .resolve(api_key.clone(), gateway_team.clone());
        connection.api_key = Some(api_key.clone());
        connection.credential_source = Some(credential_source);
        connection.credential_refresh_after_ms = refresh_after_ms;
        connection.account_id = account_id.clone();
        connection.gateway_team = gateway_team;
    }

    let mut settings = handles.session.settings_mut();
    settings.authorization = api_key.clone().into();
    settings.api_key = Some(api_key);
    settings.credential_source = Some(credential_source);
    settings.credential_refresh_after_ms = refresh_after_ms;
    settings.account_id = account_id;
}
