use std::collections::HashSet;
use std::sync::Arc;

use axum::http::HeaderValue;
use buffa::Message;
use connectrpc::{ConnectError, ErrorCode, Limits, RequestContext, Response, Router, ServiceResult, handler_fn};
use grpc_nats_micro::{ContentType, ReplyError, status_codec::decode_reply};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};
use trogon_secrets_client::TenantAccount;
use trogonai_proto::model_access::provider_management::v1alpha1::{
    ListEligibleCredentialsRequest as Lookup, ListEligibleCredentialsResponse as References,
};

use super::{Sessions, same_origin};
use crate::constants::{MAX_CONTROL_RECORD_BYTES, NATS_TIMEOUT};
use crate::credential_directory::{METHOD, SERVICE};

const RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderCredentialService";

pub(super) struct Relay {
    pub(super) tenant: TenantAccount,
    pub(super) nats: NatsConfig,
}

fn unavailable() -> ConnectError {
    ConnectError::new(ErrorCode::Unavailable, "credential directory unavailable")
}

fn unauthenticated() -> ConnectError {
    ConnectError::new(ErrorCode::Unauthenticated, "sign in required")
}

fn fault(error: ReplyError) -> ConnectError {
    let ReplyError::Service(status) = error else {
        return unavailable();
    };
    let code = u32::try_from(status.code().to_i32())
        .ok()
        .and_then(ErrorCode::from_grpc_code)
        .unwrap_or(ErrorCode::Unknown);
    ConnectError::new(code, "credential lookup failed")
}

impl Relay {
    pub(super) fn service(self, origin: HeaderValue, sessions: Sessions) -> Router {
        let relay = Arc::new(self);
        let handler = handler_fn(move |ctx: RequestContext, query: Lookup| {
            let relay = relay.clone();
            let origin = origin.clone();
            let sessions = sessions.clone();
            async move { relay.list(ctx, query, &origin, &sessions).await }
        });
        Router::new().route(RPC, METHOD, handler).with_route_limits(
            &format!("{RPC}/{METHOD}"),
            Limits::default()
                .with_max_request_body_size(MAX_CONTROL_RECORD_BYTES as usize)
                .with_max_message_size(MAX_CONTROL_RECORD_BYTES as usize),
        )
    }

    async fn list(
        &self,
        ctx: RequestContext,
        query: Lookup,
        origin: &HeaderValue,
        sessions: &Sessions,
    ) -> ServiceResult<References> {
        if !same_origin(ctx.headers(), origin) {
            return Err(ConnectError::new(ErrorCode::PermissionDenied, "same origin required"));
        }
        let person = sessions.authenticate(ctx.headers()).ok_or_else(unauthenticated)?;
        let result = tokio::time::timeout(NATS_TIMEOUT, self.request(&person, query)).await;
        if sessions.authenticate(ctx.headers()).as_ref() != Some(&person) {
            return Err(unauthenticated());
        }
        Response::ok(result.map_err(|_| unavailable())??)
    }

    async fn request(&self, person: &SubjectPrincipal, query: Lookup) -> Result<References, ConnectError> {
        let tenant = &self.tenant;
        let inbox = DottedNatsToken::new(format!("_INBOX.{tenant}.{person}")).map_err(|_| unavailable())?;
        let client = connect_once_with_inbox_prefix(&self.nats, self.nats.auth.clone(), NATS_TIMEOUT, &inbox)
            .await
            .map_err(|_| unavailable())?;
        let subject = format!("{tenant}.model_access.v1.{person}.{SERVICE}.{METHOD}");
        let reply = client
            .request(subject, query.encode_to_vec().into())
            .await
            .map_err(|_| unavailable())?;
        let references: References =
            decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).map_err(fault)?;
        let mut seen = HashSet::new();
        if references.secret_refs.len() > 256
            || references.secret_refs.iter().any(|id| {
                id.len() != 43
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    || !seen.insert(id)
            })
        {
            return Err(ConnectError::new(
                ErrorCode::DataLoss,
                "invalid credential directory response",
            ));
        }
        Ok(references)
    }
}
