use std::sync::Arc;

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Request, State};
use axum::response::Response;

use crate::constants::WS_TOKEN_PROTOCOL_PREFIX;
use crate::session_token::session_token_hash;
use crate::ws_token::extract_ws_token;
use crate::{AppState, HttpError, SessionRecord};

pub(crate) async fn lookup_session(state: &AppState, token: &str) -> Result<(SessionRecord, String), HttpError> {
    let hash = session_token_hash(token)?;
    let session = state.sessions.lookup(&hash).await?.ok_or(HttpError::InvalidSession)?;
    if session.is_expired()? {
        return Err(HttpError::InvalidSession);
    }
    Ok((session, hash))
}

/// Authenticates a socket request by its session token and serves the socket.
pub async fn ws_upgrade(
    State(state): State<AppState>,
    upgrade: WebSocketUpgrade,
    request: Request,
) -> Result<Response, HttpError> {
    let directory = request
        .extensions()
        .get::<crate::terminal_directory::TerminalDirectory>()
        .cloned();
    let token = extract_ws_token(request.headers()).ok_or(HttpError::MissingToken)?;
    let (session, hash) = lookup_session(&state, &token).await?;
    let directory = directory.map(|directory| directory.for_session(hash));

    let backend = Arc::clone(&state.backend);
    let sessions = Arc::clone(&state.sessions);
    let preview = state.preview.clone();
    let protocol = format!("{WS_TOKEN_PROTOCOL_PREFIX}{token}");
    Ok(upgrade.protocols([protocol]).on_upgrade(move |socket| {
        crate::handle_socket::serve_socket(socket, session, backend, sessions, preview, directory)
    }))
}
