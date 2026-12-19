use std::sync::Arc;

use axum::Router;
use axum::middleware::from_fn_with_state;
use axum::routing::{any, get, post};

use crate::handlers::{
    bind, exec, exec_detached_stream, exec_kill, exec_poll, exec_write_stdin, files_read, files_write,
    group_membership, groups_create, identity, proxy, readyz, terminal_op, terminal_open, users_create,
};
use crate::protocol_admission::admit_protocol;
use crate::{
    AgentState, BIND_PATH, EXEC_KILL_PATH, EXEC_PATH, EXEC_POLL_PATH, EXEC_WRITE_STDIN_PATH, FILES_READ_PATH,
    FILES_WRITE_PATH, GROUP_MEMBERSHIP_PATH, GROUPS_CREATE_PATH, IDENTITY_PATH, READYZ_PATH, TERMINAL_OP_PATH,
    TERMINAL_OPEN_PATH, USERS_CREATE_PATH,
};

/// The agent's HTTP surface: its own routes, with everything else reverse-proxied to the lease's exposed port.
pub fn router(state: Arc<AgentState>) -> Router {
    request_limits(agent_routes())
        .fallback(any(proxy))
        .layer(from_fn_with_state(Arc::clone(&state), admit_protocol))
        .with_state(state)
}

/// Firecracker's worker-only vsock exposes the agent protocol without a tenant application proxy.
pub fn vsock_router(state: Arc<AgentState>) -> Router {
    request_limits(agent_routes())
        .layer(from_fn_with_state(Arc::clone(&state), admit_protocol))
        .with_state(state)
}

/// Dedicated worker control surface for an authenticated guest connection.
pub fn control_router(state: Arc<AgentState>) -> Router {
    let routes = agent_routes();
    #[cfg(all(target_os = "macos", feature = "native-workspace"))]
    let routes = routes.route(
        crate::PREPARE_WORKSPACE_PATH,
        post(crate::workspace_startup::prepare).layer(axum::extract::DefaultBodyLimit::max(
            trogon_sandbox_workspace_index::MAX_INDEX_PREPARATION_BYTES,
        )),
    );
    request_limits(
        routes
            .route(crate::EXEC_DETACHED_STREAM_PATH, post(exec_detached_stream))
            .route(crate::APPLICATION_PORTS_PATH, post(crate::application_http::declare))
            .route(
                crate::APPLICATION_HTTP_PATH,
                post(crate::application_http::preview).layer(axum::extract::DefaultBodyLimit::max(1024 * 1024)),
            )
            .route(crate::FILE_OP_PATH, post(crate::guest_file_op::execute))
            .route(crate::COLD_DISK_FLUSH_PATH, post(flush_idle_guest)),
    )
    .layer(from_fn_with_state(Arc::clone(&state), admit_protocol))
    .with_state(state)
}

async fn flush_idle_guest(
    axum::extract::State(state): axum::extract::State<Arc<AgentState>>,
) -> axum::http::StatusCode {
    if state.executions.has_running_commands().await || state.terminals.open_count() > 0 {
        return axum::http::StatusCode::CONFLICT;
    }
    if tokio::task::spawn_blocking(|| unsafe { libc::sync() }).await.is_err() {
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR;
    }
    axum::http::StatusCode::NO_CONTENT
}

fn agent_routes() -> Router<Arc<AgentState>> {
    Router::new()
        .route(READYZ_PATH, get(readyz))
        .route(BIND_PATH, post(bind))
        .route(EXEC_PATH, post(exec))
        .route(EXEC_POLL_PATH, post(exec_poll))
        .route(EXEC_KILL_PATH, post(exec_kill))
        .route(EXEC_WRITE_STDIN_PATH, post(exec_write_stdin))
        .route(FILES_WRITE_PATH, post(files_write))
        .route(FILES_READ_PATH, post(files_read))
        .route(TERMINAL_OPEN_PATH, post(terminal_open))
        .route(TERMINAL_OP_PATH, post(terminal_op))
        .route(USERS_CREATE_PATH, post(users_create))
        .route(GROUPS_CREATE_PATH, post(groups_create))
        .route(GROUP_MEMBERSHIP_PATH, post(group_membership))
        .route(IDENTITY_PATH, get(identity))
}

fn request_limits(router: Router<Arc<AgentState>>) -> Router<Arc<AgentState>> {
    router
        .layer(axum::extract::DefaultBodyLimit::max(
            trogon_sandbox_protocol::nats_transfer::MAX_TRANSFER_BYTES,
        ))
        .layer(
            tower::ServiceBuilder::new()
                .layer(tower_http::limit::RequestBodyLimitLayer::new(
                    trogon_sandbox_protocol::nats_transfer::MAX_TRANSFER_BYTES,
                ))
                .layer(tower_http::timeout::RequestBodyTimeoutLayer::new(
                    std::time::Duration::from_secs(30),
                )),
        )
}
