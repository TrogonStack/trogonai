use axum::Router;
use axum::extract::ws::WebSocket;
use axum::http::HeaderValue;
use axum::routing::{any, get, post};
use tower_http::cors::{Any, CorsLayer};

use crate::terminal_directory::TerminalDirectory;
use crate::{AppState, CorsOriginError, HttpError, create_session, preview_path, preview_root, ws_upgrade};

/// The gateway's routes. `cors_origins` lists the browser origins allowed to call it; none allows no cross-origin
/// calls.
pub fn router(state: AppState, cors_origins: Vec<HeaderValue>) -> Router {
    TerminalGateway::new(state).router(cors_origins)
}

/// One authority and its live terminal directory. JetStream holds recovery claims across restarts.
#[derive(Clone)]
pub struct TerminalGateway {
    state: AppState,
    directory: TerminalDirectory,
}

impl TerminalGateway {
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            directory: TerminalDirectory::default(),
        }
    }

    /// Builds routes that share persistent terminals with every clone of this gateway.
    pub fn router(&self, cors_origins: Vec<HeaderValue>) -> Router {
        Router::new()
            .route("/v1/sessions", post(create_session))
            .route("/v1/ws", get(ws_upgrade).layer(axum::Extension(self.directory.clone())))
            .route("/v1/preview/{lease_id}/{port}/{token}", any(preview_root))
            .route("/v1/preview/{lease_id}/{port}/{token}/", any(preview_root))
            .route("/v1/preview/{lease_id}/{port}/{token}/{*rest}", any(preview_path))
            .layer(build_cors(cors_origins))
            .with_state(self.state.clone())
    }

    /// Authenticates a custom upgraded socket using this gateway's session store.
    /// The caller must enforce the origin policy before upgrading.
    pub async fn handle_socket(&self, socket: WebSocket, token: &str) -> Result<(), HttpError> {
        let (session, hash) = crate::ws_upgrade::lookup_session(&self.state, token).await?;
        crate::handle_socket::serve_socket(
            socket,
            session,
            self.state.backend.clone(),
            self.state.sessions.clone(),
            self.state.preview.clone(),
            Some(self.directory.clone().for_session(hash)),
        )
        .await;
        Ok(())
    }
}

/// The configured browser origins as header values. An origin that is not a valid header value is refused, so a typo
/// cannot silently leave a browser origin out.
pub fn parse_cors_origins(origins: &[String]) -> Result<Vec<HeaderValue>, CorsOriginError> {
    origins
        .iter()
        .map(|origin| {
            origin.parse().map_err(|_| CorsOriginError {
                origin: origin.escape_debug().to_string(),
            })
        })
        .collect()
}

fn build_cors(origins: Vec<HeaderValue>) -> CorsLayer {
    if origins.is_empty() {
        return CorsLayer::new();
    }
    CorsLayer::new()
        .allow_origin(origins)
        .allow_methods(Any)
        .allow_headers(Any)
}
