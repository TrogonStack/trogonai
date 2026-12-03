#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
use board_runtime::{Store, access::Caller};
use connectrpc::{ConnectError, ErrorCode, RequestContext};
use std::sync::Arc;
pub mod auth;
mod inspector_sync;
mod preview;
pub mod reactors;
pub mod rpc;
pub mod telemetry;
pub mod transport;
mod vercel_reads;
mod vercel_wake_http;
pub use vercel_reads::{
    VercelAppBinding, VercelBindings, VercelProjectBinding, VercelRepositoryBinding, VercelUserBinding,
    VercelWakeDelivery, VercelWakeTarget, VercelWatcherWakes,
};
pub use vercel_wake_http::{VercelHttpWakeDelivery, VercelWakeCredential};

#[derive(Clone)]
pub struct Gateway {
    pub store: Store,
    pub auth: Arc<dyn auth::Authority>,
}

impl Gateway {
    pub async fn tick_slack_replies(&self, board: &str) -> anyhow::Result<()> {
        self.store
            .tick_slack_replies(board, async |owner| self.auth.recall(&self.store, board, owner).await)
            .await
    }

    pub async fn caller(&self, ctx: &RequestContext, board_id: &str) -> Result<Caller, ConnectError> {
        crate::telemetry::authenticate(self.resolve_caller(ctx, board_id)).await
    }

    async fn resolve_caller(&self, ctx: &RequestContext, board_id: &str) -> Result<Caller, ConnectError> {
        let bearer = ctx
            .headers()
            .get(http::header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.split_once(' '))
            .filter(|(scheme, value)| scheme.eq_ignore_ascii_case("bearer") && !value.is_empty())
            .map(|(_, value)| value)
            .ok_or_else(|| ConnectError::new(ErrorCode::Unauthenticated, "bearer credential required"))?;
        if !board_id.is_empty() {
            board_runtime::board_id(board_id).map_err(rpc::service_error)?;
        }
        let profile = ctx
            .headers()
            .get("board-profile")
            .map(|h| h.to_str())
            .transpose()
            .map_err(|_| ConnectError::new(ErrorCode::InvalidArgument, "invalid profile selector"))?;
        if bearer.starts_with(board_runtime::handles::PREFIX) {
            let invalid = || ConnectError::new(ErrorCode::Unauthenticated, "invalid or expired handle");
            let owner = self
                .store
                .handles
                .resolve(bearer, board_id)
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
                .recall(&self.store, board_id, &owner)
                .await
                .map_err(|_| ConnectError::new(ErrorCode::Unavailable, "membership service unavailable"))?
                .ok_or_else(invalid);
        }
        self.auth.caller(&self.store, board_id, bearer, profile).await
    }

    pub async fn narrow_handle_credential(
        &self,
        ctx: &RequestContext,
        board: &str,
        profile: &str,
        permissions: board_domain::board::Permissions,
        ttl_seconds: u32,
    ) -> Result<(String, u64), ConnectError> {
        use board_runtime::handles::{MAX_TTL_SECONDS, now};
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
            .issue(board, owner)
            .await
            .map_err(|_| ConnectError::new(ErrorCode::Unavailable, "handle store unavailable"))?;
        Ok((token, expires_at))
    }
}
