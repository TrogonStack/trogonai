use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use super::TokenEndpoint;

pub(crate) struct LoopbackRefreshProvider {
    pub(crate) endpoint: TokenEndpoint,
    state: Arc<Mutex<RefreshState>>,
    _server: JoinSet<()>,
}

struct RefreshState {
    generation: u32,
    requests: usize,
}

impl LoopbackRefreshProvider {
    pub(crate) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind OAuth fixture");
        let address = listener.local_addr().expect("fixture address");
        let state = Arc::new(Mutex::new(RefreshState {
            generation: 1,
            requests: 0,
        }));
        let app = Router::new()
            .route("/token", post(token))
            .route("/resource", get(resource))
            .with_state(Arc::clone(&state));
        let mut server = JoinSet::new();
        server.spawn(async move { axum::serve(listener, app).await.expect("serve OAuth fixture") });
        Self {
            endpoint: TokenEndpoint::parse_fixture(&format!("http://{address}/token")).expect("fixture endpoint"),
            state,
            _server: server,
        }
    }

    pub(crate) fn requests(&self) -> usize {
        self.state.lock().expect("provider refresh state").requests
    }

    pub(crate) fn resource_url(&self) -> url::Url {
        self.endpoint.as_url().join("/resource").expect("fixture resource")
    }
}

#[derive(Deserialize)]
struct RefreshForm {
    grant_type: String,
    refresh_token: String,
}

async fn token(
    State(state): State<Arc<Mutex<RefreshState>>>,
    Form(form): Form<RefreshForm>,
) -> (StatusCode, Json<Value>) {
    let mut state = state.lock().expect("provider refresh state");
    state.requests += 1;
    if form.grant_type != "refresh_token" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "unsupported_grant_type"})),
        );
    }
    if form.refresh_token != format!("fixture-refresh-{}", state.generation) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"})));
    }
    state.generation += 1;
    (
        StatusCode::OK,
        Json(json!({
            "access_token": format!("fixture-access-{}", state.generation),
            "token_type": "Bearer",
            "refresh_token": format!("fixture-refresh-{}", state.generation),
            "expires_in": 60,
            "scope": "read",
        })),
    )
}

async fn resource(State(state): State<Arc<Mutex<RefreshState>>>, headers: HeaderMap) -> (StatusCode, Json<Value>) {
    let generation = state.lock().expect("provider refresh state").generation;
    let expected = format!("Bearer fixture-access-{generation}");
    if headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()) != Some(expected.as_str()) {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "invalid_token"})));
    }
    (StatusCode::OK, Json(json!({"account": "fixture-account"})))
}
