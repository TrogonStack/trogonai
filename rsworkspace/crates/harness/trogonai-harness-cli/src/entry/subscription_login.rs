//! Browser OAuth for Codex and Grok subscription login.
//!
//! The protocol helpers live in `trogonai_harness_auth`. This module binds a loopback
//! socket, opens the authorization URL, exchanges the code, and writes the
//! subscription session the credential resolver already knows how to load.

mod constants;

use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_auth::{
    CHATGPT_BROWSER_CALLBACK_PORTS, CHATGPT_BROWSER_LOGIN_TIMEOUT, CHATGPT_ISSUER_URL, ClassifiedCallback,
    GROK_BROWSER_LOGIN_TIMEOUT, GROK_ISSUER_URL, SessionStore, SubscriptionSession, SubscriptionSessionStore,
    build_chatgpt_browser_authorization_url, build_grok_browser_authorization_url, classify_chatgpt_browser_callback,
    classify_grok_browser_callback, exchange_chatgpt_authorization_code, exchange_grok_authorization_code,
    extract_account_id, fetch_grok_account_id, generate_pkce, random_url_safe_secret,
};
use trogonai_harness_host::{CancelToken, Clock, Entropy, Environment, LoopbackError, LoopbackOpener, UrlOpener};
use trogonai_harness_host_native::NativeLoopback;
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{Profile, UnixMillis};

use super::EntryDeps;
use crate::surface::provider_activation::ProviderLoginFailure;
use constants::{CALLBACK_ACK, CHATGPT_CALLBACK_PATH, GROK_CALLBACK_PATH};

/// Where the browser is sent back to after a Codex sign-in.
///
/// The host is `localhost` rather than the `127.0.0.1` the socket is bound to, because an issuer matches a registered redirect URI as text: Codex registered `http://localhost:1455/auth/callback`, and the same callback spelled with the address is refused with `invalid_authorize_request` before the page is ever shown.
fn chatgpt_redirect_uri(port: u16) -> String {
    format!("http://localhost:{port}{CHATGPT_CALLBACK_PATH}")
}

/// Where the browser is sent back to after a Grok sign-in.
fn grok_redirect_uri(port: u16) -> String {
    format!("http://127.0.0.1:{port}{GROK_CALLBACK_PATH}")
}

/// Whether this provider uses ChatGPT/Grok loopback OAuth rather than Gateway
/// dialogue or environment credentials.
pub(super) fn subscription_browser_login_applies(provider: ProviderId) -> bool {
    matches!(provider, ProviderId::Codex | ProviderId::Grok)
}

/// Runs Codex or Grok browser login against the entry's profile.
pub(super) fn run_subscription_login(entry: &EntryDeps, provider: ProviderId) -> Result<(), ProviderLoginFailure> {
    if !subscription_browser_login_applies(provider) {
        return Err(ProviderLoginFailure::Failed);
    }
    let machine = entry.machine();
    let cancel = CancelToken::new();
    let opener = machine.url_opener();
    if provider == ProviderId::Codex {
        return block_on(login_chatgpt(
            entry.profile().sessions(),
            entry.profile().transport(),
            machine.environment.as_ref(),
            machine.clock.as_ref(),
            machine.entropy.as_ref(),
            &NativeLoopback,
            &opener,
            &cancel,
        ));
    }
    block_on(login_grok(
        entry.profile().sessions(),
        entry.profile().transport(),
        machine.environment.as_ref(),
        machine.clock.as_ref(),
        machine.entropy.as_ref(),
        &NativeLoopback,
        &opener,
        &cancel,
    ))
}

/// Signs in to ChatGPT through the browser and saves the resulting subscription session.
#[allow(
    clippy::too_many_arguments,
    reason = "browser login crosses store, transport, loopback, and opener seams"
)]
pub async fn login_chatgpt(
    sessions: &SessionStore,
    transport: &dyn trogonai_harness_auth::OAuthTransport,
    env: &dyn Environment,
    clock: &dyn Clock,
    entropy: &dyn Entropy,
    loopback: &dyn LoopbackOpener,
    opener: &dyn UrlOpener,
    cancel: &CancelToken,
) -> Result<(), ProviderLoginFailure> {
    let pkce = generate_pkce(entropy);
    let state = random_url_safe_secret(entropy);
    let socket = open_chatgpt_callback(loopback).await?;
    let redirect_uri = chatgpt_redirect_uri(socket.port());
    let authorize = build_chatgpt_browser_authorization_url(
        CHATGPT_ISSUER_URL,
        &redirect_uri,
        &pkce.challenge,
        state.expose_text(),
    );
    if !opener.open(&authorize).await {
        return Err(ProviderLoginFailure::Failed);
    }
    let target = socket
        .catch(CHATGPT_BROWSER_LOGIN_TIMEOUT, cancel)
        .await
        .map_err(map_loopback)?;
    let callback = match classify_chatgpt_browser_callback(&target, state.expose_text()) {
        ClassifiedCallback::Accepted(callback) => callback,
        ClassifiedCallback::Failed(_) => return Err(ProviderLoginFailure::AuthorizationDenied),
        ClassifiedCallback::Unrelated => return Err(ProviderLoginFailure::Failed),
    };
    let tokens = exchange_chatgpt_authorization_code(
        transport,
        env,
        &callback.code,
        pkce.verifier.expose_text(),
        &redirect_uri,
        Some(Duration::from_secs(30)),
    )
    .await
    .map_err(|_| ProviderLoginFailure::Failed)?;
    let account_id = extract_account_id(tokens.access_token.expose()).map_err(|_| ProviderLoginFailure::Failed)?;
    let session = subscription_session(
        clock,
        tokens.access_token,
        tokens.refresh_token,
        tokens.expires_in_seconds,
        account_id,
    )?;
    persist_subscription(
        sessions,
        Profile::CHATGPT_AUTH_FILE,
        "chatgpt-auth.lock",
        "ChatGPT",
        &session,
        cancel,
    )
    .await
}

/// Signs in to Grok through the browser and saves the resulting subscription session.
#[allow(
    clippy::too_many_arguments,
    reason = "browser login crosses store, transport, loopback, and opener seams"
)]
pub async fn login_grok(
    sessions: &SessionStore,
    transport: &dyn trogonai_harness_auth::OAuthTransport,
    env: &dyn Environment,
    clock: &dyn Clock,
    entropy: &dyn Entropy,
    loopback: &dyn LoopbackOpener,
    opener: &dyn UrlOpener,
    cancel: &CancelToken,
) -> Result<(), ProviderLoginFailure> {
    let pkce = generate_pkce(entropy);
    let state = random_url_safe_secret(entropy);
    let socket = loopback
        .open(GROK_CALLBACK_PATH, CALLBACK_ACK)
        .await
        .map_err(map_loopback)?;
    let redirect_uri = grok_redirect_uri(socket.port());
    let authorize =
        build_grok_browser_authorization_url(GROK_ISSUER_URL, &redirect_uri, &pkce.challenge, state.expose_text());
    if !opener.open(&authorize).await {
        return Err(ProviderLoginFailure::Failed);
    }
    let target = socket
        .catch(GROK_BROWSER_LOGIN_TIMEOUT, cancel)
        .await
        .map_err(map_loopback)?;
    let callback = match classify_grok_browser_callback(&target, state.expose_text()) {
        ClassifiedCallback::Accepted(callback) => callback,
        ClassifiedCallback::Failed(_) => return Err(ProviderLoginFailure::AuthorizationDenied),
        ClassifiedCallback::Unrelated => return Err(ProviderLoginFailure::Failed),
    };
    let tokens = exchange_grok_authorization_code(
        transport,
        env,
        &callback.code,
        pkce.verifier.expose_text(),
        &redirect_uri,
        Some(Duration::from_secs(30)),
    )
    .await
    .map_err(|_| ProviderLoginFailure::Failed)?;
    let account_id = fetch_grok_account_id(transport, env, tokens.access_token.expose())
        .await
        .map_err(|_| ProviderLoginFailure::Failed)?;
    let session = subscription_session(
        clock,
        tokens.access_token,
        tokens.refresh_token,
        tokens.expires_in_seconds,
        account_id,
    )?;
    persist_subscription(
        sessions,
        Profile::GROK_AUTH_FILE,
        "grok-auth.lock",
        "Grok",
        &session,
        cancel,
    )
    .await
}

async fn open_chatgpt_callback(
    loopback: &dyn LoopbackOpener,
) -> Result<Box<dyn trogonai_harness_host::Loopback>, ProviderLoginFailure> {
    for port in CHATGPT_BROWSER_CALLBACK_PORTS {
        if let Ok(socket) = loopback.open_at(Some(port), CHATGPT_CALLBACK_PATH, CALLBACK_ACK).await {
            return Ok(socket);
        }
    }
    loopback
        .open(CHATGPT_CALLBACK_PATH, CALLBACK_ACK)
        .await
        .map_err(map_loopback)
}

fn subscription_session(
    clock: &dyn Clock,
    access_token: trogonai_harness_types::Credential,
    refresh_token: trogonai_harness_types::Credential,
    expires_in_seconds: i64,
    account_id: String,
) -> Result<SubscriptionSession, ProviderLoginFailure> {
    let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
    let expires_ms = expires_in_seconds
        .checked_mul(1_000)
        .and_then(|duration| now.as_millis().checked_add(duration))
        .ok_or(ProviderLoginFailure::Failed)?;
    Ok(SubscriptionSession {
        access_token,
        refresh_token,
        expires_at: UnixMillis::new(expires_ms),
        account_id,
    })
}

async fn persist_subscription(
    sessions: &SessionStore,
    auth_file: &'static str,
    lock_file: &'static str,
    label: &'static str,
    session: &SubscriptionSession,
    cancel: &CancelToken,
) -> Result<(), ProviderLoginFailure> {
    let store: SubscriptionSessionStore = sessions.subscription_store(auth_file, lock_file, label);
    let mutation = store.begin(cancel).await.map_err(|_| ProviderLoginFailure::Failed)?;
    mutation.save(session).await.map_err(|_| ProviderLoginFailure::Failed)
}

fn map_loopback(error: LoopbackError) -> ProviderLoginFailure {
    match error {
        LoopbackError::TimedOut => ProviderLoginFailure::AuthorizationExpired,
        LoopbackError::Cancelled => ProviderLoginFailure::Failed,
        LoopbackError::Unsupported
        | LoopbackError::NotOpened(_)
        | LoopbackError::Unexpected
        | LoopbackError::Failed(_) => ProviderLoginFailure::Failed,
    }
}

#[cfg(test)]
mod tests;
