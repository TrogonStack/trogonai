// Deep futures overflow 2 MiB tokio worker stacks in debug builds (#2541): box them.
#![cfg_attr(not(test), deny(clippy::large_futures))]
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
// The Store futures are boxed (#2541); proving the boxed handler futures `Send`
// nests deeper than the default limit.
#![recursion_limit = "256"]
use axum::response::IntoResponse;
use board_client::trogonai::board::v1alpha1::{BOARD_SERVICE_SERVICE_NAME, BoardServiceExt};
use board_runtime::handles::{MAX_TTL_SECONDS, now};
use board_runtime::{Store, access::Caller};
use connectrpc::{ConnectError, ErrorCode, RequestContext};
use std::{borrow::Cow, sync::Arc};
pub mod auth;
pub mod gateway_ingress;
mod inspector_sync;
mod live_run_probe;
pub mod nats_connection;
mod preview;
pub mod reactors;
pub mod rpc;
pub mod sign_in;
pub mod telemetry;
pub mod transport;
mod vercel_reads;
mod vercel_wake_http;
mod wire_error;
pub use vercel_reads::{
    VercelAppBinding, VercelBindings, VercelProjectBinding, VercelRepositoryBinding, VercelSlackSources,
    VercelUserBinding, VercelWakeDelivery, VercelWakeTarget, VercelWatcherWakes,
};
pub use vercel_wake_http::{VercelHttpWakeDelivery, VercelWakeCredential};

#[derive(Clone)]
pub struct Gateway {
    pub store: Store,
    pub auth: Arc<dyn auth::Authority>,
}

enum Credential<'a> {
    Session(sign_in::SessionId),
    External(Box<trogon_dashboard_auth::proxy::ProxyIdentity>),
    Bearer(&'a str),
}

impl Gateway {
    async fn for_board(&self, board: &str) -> Result<Cow<'_, Self>, ConnectError> {
        Ok(
            match self.store.scoped_to_board(board).await.map_err(rpc::service_error)? {
                Cow::Borrowed(_) => Cow::Borrowed(self),
                Cow::Owned(store) => Cow::Owned(Self {
                    store,
                    auth: self.auth.clone(),
                }),
            },
        )
    }

    pub async fn caller(&self, ctx: &RequestContext, board_id: &str) -> Result<Caller, ConnectError> {
        crate::telemetry::authenticate(self.resolve_caller(ctx, board_id)).await
    }

    async fn credential<'a>(&self, headers: &'a http::HeaderMap) -> Result<Credential<'a>, ConnectError> {
        let required = || ConnectError::new(ErrorCode::Unauthenticated, "bearer credential required");
        let changed = || {
            ConnectError::new(
                ErrorCode::Aborted,
                "browser session changed in another tab; reload the page",
            )
        };
        if let Some(proxy) = self.auth.trusted_proxy() {
            let identity = proxy.authenticate(headers).await.map_err(|_| required())?;
            if !identity.matches_session(headers, sign_in::SESSION_TAG_HEADER) {
                return Err(changed());
            }
            return Ok(Credential::External(Box::new(identity)));
        }
        // An Authorization header always wins, so a browser session never changes what a bearer resolves to.
        Ok(match headers.get(http::header::AUTHORIZATION) {
            Some(header) => Credential::Bearer(
                header
                    .to_str()
                    .ok()
                    .and_then(|h| h.split_once(' '))
                    .filter(|(scheme, value)| scheme.eq_ignore_ascii_case("bearer") && !value.is_empty())
                    .map(|(_, value)| value)
                    .ok_or_else(required)?,
            ),
            None => {
                let session = sign_in::session_id(headers).ok_or_else(required)?;
                if !sign_in::session_tag_matches(headers, &session) {
                    return Err(changed());
                }
                Credential::Session(session)
            }
        })
    }

    async fn resolve_caller(&self, ctx: &RequestContext, board_id: &str) -> Result<Caller, ConnectError> {
        let credential = self.credential(ctx.headers()).await?;
        if !board_id.is_empty() {
            board_runtime::board_id(board_id).map_err(rpc::service_error)?;
        }
        let store = self.store.for_board(board_id).await.map_err(rpc::service_error)?;
        let profile = ctx
            .headers()
            .get("board-profile")
            .map(|h| h.to_str())
            .transpose()
            .map_err(|_| ConnectError::new(ErrorCode::InvalidArgument, "invalid profile selector"))?;
        let bearer = match credential {
            Credential::Session(session) => return self.auth.session_caller(store, board_id, &session, profile).await,
            Credential::External(identity) => {
                return self.auth.external_caller(store, board_id, &identity, profile).await;
            }
            Credential::Bearer(bearer) => bearer,
        };
        if bearer.starts_with(board_runtime::handles::PREFIX) {
            let invalid = || ConnectError::new(ErrorCode::Unauthenticated, "invalid or expired handle");
            let owner = store
                .handles
                .resolve(self.store.tenant_id(), bearer, board_id)
                .await
                .map_err(|_| ConnectError::new(ErrorCode::Unavailable, "handle store unavailable"))?
                .ok_or_else(invalid)?;
            if profile.is_some_and(|p| Some(p) != owner.profile.as_deref()) {
                return Err(ConnectError::new(
                    ErrorCode::PermissionDenied,
                    "handle profile is fixed",
                ));
            }
            return self
                .auth
                .recall(store, board_id, &owner)
                .await
                .map_err(|_| ConnectError::new(ErrorCode::Unavailable, "membership service unavailable"))?
                .ok_or_else(invalid);
        }
        self.auth.caller(store, board_id, bearer, profile).await
    }

    pub async fn narrow_handle_credential(
        &self,
        ctx: &RequestContext,
        board: &str,
        profile: &str,
        permissions: board_domain::board::Permissions,
        ttl_seconds: u32,
    ) -> Result<(String, u64), ConnectError> {
        // ADR 0018: a browser session never becomes a bearer that page script could read and carry elsewhere.
        if self.auth.trusted_proxy().is_some() || !ctx.headers().contains_key(http::header::AUTHORIZATION) {
            return Err(ConnectError::new(
                ErrorCode::PermissionDenied,
                "handles require a bearer credential",
            ));
        }
        let caller = self.caller(ctx, board).await?;
        if !auth::valid_profile(profile) || ttl_seconds > MAX_TTL_SECONDS {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid profile or handle lifetime",
            ));
        }
        if !permissions.is_subset(&caller.access.role_cap)
            || caller
                .access
                .delegated_cap
                .as_ref()
                .is_some_and(|parent| !permissions.is_subset(parent) || caller.profile.as_deref() != Some(profile))
        {
            return Err(ConnectError::new(
                ErrorCode::PermissionDenied,
                "requested handle exceeds caller authority",
            ));
        }
        let state = self
            .store
            .board_state(board)
            .await
            .map_err(|_| ConnectError::new(ErrorCode::Unavailable, "board lookup failed"))?;
        if state.resolve_board(&caller.access).permissions.is_empty()
            && !state
                .channels()
                .iter()
                .any(|channel| !state.resolve(&caller.access, channel).permissions.is_empty())
        {
            return Err(ConnectError::new(ErrorCode::PermissionDenied, "board access required"));
        }
        let deadline = caller
            .credential_until
            .ok_or_else(|| ConnectError::new(ErrorCode::Unauthenticated, "credential deadline required"))?;
        let ttl = if ttl_seconds == 0 { 300 } else { ttl_seconds };
        let now = now().map_err(|_| ConnectError::new(ErrorCode::Unavailable, "system clock unavailable"))?;
        let expires_at = deadline.min(now + u64::from(ttl));
        if expires_at <= now {
            return Err(ConnectError::new(ErrorCode::Unauthenticated, "credential expired"));
        }
        let mut owner = caller.owner();
        owner.profile = Some(profile.to_owned());
        owner.delegated_cap = Some(permissions);
        owner.delegated_until = Some(expires_at);
        let token = self
            .store
            .handles
            .issue(self.store.tenant_id(), board, owner)
            .await
            .map_err(|_| ConnectError::new(ErrorCode::Unavailable, "handle store unavailable"))?;
        Ok((token, expires_at))
    }
}

impl Gateway {
    pub fn router(&self) -> axum::Router {
        let gateway = Arc::new(self.clone());
        let rpc = gateway.clone().register(connectrpc::Router::new());
        axum::Router::new()
            .merge(crate::vercel_reads::native_attachment_routes())
            .route(
                "/v1alpha1/boards/{board}/threads/{thread}/external",
                axum::routing::get(crate::inspector_sync::read),
            )
            .route(
                "/v1alpha1/boards/{board}/threads/{thread}/live-run",
                axum::routing::get(crate::live_run_probe::read),
            )
            .route(
                "/v1alpha1/boards/{board}/issues/{issue}/attachments/{number}/download",
                axum::routing::get(transport::download_attachment),
            )
            .route("/v1alpha1/{*rest}", axum::routing::any(transport::rest))
            .with_state(gateway)
            // Keep disabled dashboard requests out of Connect's protocol and content-type negotiation.
            .route_service(
                &format!("/{BOARD_SERVICE_SERVICE_NAME}/{{method}}"),
                rpc.into_axum_service(),
            )
    }

    fn dashboard() -> axum::Router {
        axum::Router::new()
            .merge(crate::preview::routes())
            .route(
                "/board",
                axum::routing::get(async || axum::response::Html(include_str!("../web/index.html"))),
            )
            .route(
                "/board/inspect",
                axum::routing::get(async || axum::response::Html(include_str!("../web/inspector.html"))),
            )
            .route(
                "/board/inspect.css",
                axum::routing::get(async || ([("content-type", "text/css")], include_str!("../web/inspector.css"))),
            )
            .route(
                "/board/inspect.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/inspector.js"),
                    )
                }),
            )
            .route(
                "/board/inspect-terminal.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/inspector-terminal.js"),
                    )
                }),
            )
            .route(
                "/board/inspect-emojis.js",
                axum::routing::get(async || {
                    match serde_json::to_string(&board_domain::emoji::catalog().collect::<Vec<_>>()) {
                        Ok(catalog) => (
                            [("content-type", "text/javascript")],
                            format!("export const reactionCatalog = {catalog};"),
                        )
                            .into_response(),
                        Err(_) => wire_error::failure(ConnectError::new(
                            ErrorCode::Internal,
                            "could not render reaction catalog",
                        )),
                    }
                }),
            )
            .route(
                "/board.css",
                axum::routing::get(async || ([("content-type", "text/css")], include_str!("../web/board.css"))),
            )
            .route(
                "/board.js",
                axum::routing::get(async || ([("content-type", "text/javascript")], include_str!("../web/board.js"))),
            )
            .route(
                "/resource-id.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/resource-id.js"),
                    )
                }),
            )
            .route(
                "/projects.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/projects.js"),
                    )
                }),
            )
            .route(
                "/github-automation.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/github-automation.js"),
                    )
                }),
            )
            .route(
                "/insights.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/insights.js"),
                    )
                }),
            )
            .route(
                "/workflow.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/workflow.js"),
                    )
                }),
            )
            .route(
                "/inbox.js",
                axum::routing::get(async || ([("content-type", "text/javascript")], include_str!("../web/inbox.js"))),
            )
            .route(
                "/issue-metadata.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/issue-metadata.js"),
                    )
                }),
            )
            .route(
                "/hierarchy.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/hierarchy.js"),
                    )
                }),
            )
            .route(
                "/swimlanes.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/swimlanes.js"),
                    )
                }),
            )
            .route(
                "/tenant-fields.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/tenant-fields.js"),
                    )
                }),
            )
            .route(
                "/suggestions.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/suggestions.js"),
                    )
                }),
            )
            .route(
                "/clone.js",
                axum::routing::get(async || ([("content-type", "text/javascript")], include_str!("../web/clone.js"))),
            )
            .route(
                "/transfer.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/transfer.js"),
                    )
                }),
            )
            .route(
                "/dashboard.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/dashboard.js"),
                    )
                }),
            )
            .route(
                "/forms.js",
                axum::routing::get(async || ([("content-type", "text/javascript")], include_str!("../web/forms.js"))),
            )
            .route(
                "/session.js",
                axum::routing::get(async || ([("content-type", "text/javascript")], include_str!("../web/session.js"))),
            )
            .route(
                "/triage.js",
                axum::routing::get(async || ([("content-type", "text/javascript")], include_str!("../web/triage.js"))),
            )
            .route(
                "/markdown.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/markdown.js"),
                    )
                }),
            )
            .route(
                "/artifacts.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/artifacts.js"),
                    )
                }),
            )
    }
}
