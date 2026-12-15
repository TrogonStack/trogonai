use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use axum::http::HeaderValue;
use buffa::Message;
use connectrpc::{ConnectError, ErrorCode, Limits, RequestContext, Response, Router, ServiceResult, handler_fn};
use grpc_nats_micro::{ContentType, ReplyError, status_codec::decode_reply};
use serde::de::DeserializeOwned;
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};
use trogon_secrets_client::TenantAccount;
use trogonai_proto::model_access::provider_management::v1alpha1::{
    ActivateConnectionRequest as Activation, ActivateConnectionResponse as Activated,
    EnrollApprovedCredentialRequest as Enrollment, EnrollApprovedCredentialResponse as Confirmation,
    GetConnectionStatusRequest as Query, GetConnectionStatusResponse as View, ListEligibleCredentialsRequest as Lookup,
    ListEligibleCredentialsResponse as References, RegisterConnectionRequest as Registration,
    RegisterConnectionResponse as Registered, RevokeConnectionRequest as Revocation,
    RevokeConnectionResponse as Revoked, ValidateConnectionRequest as Validation,
    ValidateConnectionResponse as Validated,
};

use super::{Sessions, same_origin};
use crate::constants::{MAX_CONTROL_RECORD_BYTES, NATS_TIMEOUT};
use crate::credential_directory::METHOD;
use crate::{activation, connection_status, registration, revocation, validation};

const RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderCredentialService";

const REGISTRATION_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderRegistrationService";
const VALIDATION_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderValidationService";
const ACTIVATION_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderActivationService";
const REVOCATION_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderRevocationService";
const STATUS_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderConnectionStatusService";
const ENROLLMENT_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderEnrollmentService";
const ENROLL: &str = "EnrollApprovedCredential";

pub(super) struct Relay {
    pub(super) tenant: TenantAccount,
    pub(super) nats: NatsConfig,
}

fn unavailable() -> ConnectError {
    ConnectError::new(ErrorCode::Unavailable, "provider settings unavailable")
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
    ConnectError::new(code, "provider settings request failed")
}

fn valid_reference(id: &str) -> bool {
    id.len() == 43
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

struct BrowserRelay {
    relay: Relay,
    origin: HeaderValue,
    sessions: Sessions,
}

impl Relay {
    pub(super) fn service(self, origin: HeaderValue, sessions: Sessions) -> Router {
        let browser = Arc::new(BrowserRelay {
            relay: self,
            origin,
            sessions,
        });
        let reader = browser.clone();
        let lookup = handler_fn(move |ctx: RequestContext, query: Lookup| {
            let reader = reader.clone();
            async move { reader.list(ctx, query).await }
        });
        let observer = browser.clone();
        let status = handler_fn(move |ctx: RequestContext, query: Query| {
            let observer = observer.clone();
            async move { observer.status(ctx, query).await }
        });
        let registrar = browser.clone();
        let register = handler_fn(move |ctx: RequestContext, request: Registration| {
            let registrar = registrar.clone();
            async move { registrar.register(ctx, request).await }
        });
        let validator = browser.clone();
        let validate = handler_fn(move |ctx: RequestContext, request: Validation| {
            let validator = validator.clone();
            async move { validator.validate(ctx, request).await }
        });
        let activator = browser.clone();
        let activate = handler_fn(move |ctx: RequestContext, request: Activation| {
            let activator = activator.clone();
            async move { activator.activate(ctx, request).await }
        });
        let writer = browser.clone();
        let revoke = handler_fn(move |ctx: RequestContext, request: Revocation| {
            let writer = writer.clone();
            async move { writer.revoke(ctx, request).await }
        });
        let enroll = handler_fn(move |ctx: RequestContext, request: Enrollment| {
            let browser = browser.clone();
            async move { browser.enroll(ctx, request).await }
        });
        let limits = Limits::default()
            .with_max_request_body_size(MAX_CONTROL_RECORD_BYTES as usize)
            .with_max_message_size(MAX_CONTROL_RECORD_BYTES as usize);
        Router::new()
            .route(RPC, METHOD, lookup)
            .with_route_limits(&format!("{RPC}/{METHOD}"), limits)
            .route(STATUS_RPC, connection_status::METHOD, status)
            .with_route_limits(&format!("{STATUS_RPC}/{}", connection_status::METHOD), limits)
            .route(REGISTRATION_RPC, registration::METHOD, register)
            .with_route_limits(&format!("{REGISTRATION_RPC}/{}", registration::METHOD), limits)
            .route(VALIDATION_RPC, validation::METHOD, validate)
            .with_route_limits(&format!("{VALIDATION_RPC}/{}", validation::METHOD), limits)
            .route(ACTIVATION_RPC, activation::METHOD, activate)
            .with_route_limits(&format!("{ACTIVATION_RPC}/{}", activation::METHOD), limits)
            .route(REVOCATION_RPC, revocation::METHOD, revoke)
            .with_route_limits(&format!("{REVOCATION_RPC}/{}", revocation::METHOD), limits)
            .route(ENROLLMENT_RPC, ENROLL, enroll)
            .with_route_limits(&format!("{ENROLLMENT_RPC}/{ENROLL}"), limits)
    }
}

impl BrowserRelay {
    async fn request<R: Message + DeserializeOwned>(
        &self,
        ctx: RequestContext,
        method: &'static str,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<R, ConnectError> {
        if !same_origin(ctx.headers(), &self.origin) {
            return Err(ConnectError::new(ErrorCode::PermissionDenied, "same origin required"));
        }
        let authenticate = || self.sessions.authenticate(ctx.headers()).ok_or_else(unauthenticated);
        let person = authenticate()?;
        let nats = &self.relay.nats;
        let tenant = &self.relay.tenant;
        let inbox = DottedNatsToken::new(format!("_INBOX.{tenant}.{person}")).map_err(|_| unavailable())?;
        let request = async {
            let client = connect_once_with_inbox_prefix(nats, nats.auth.clone(), NATS_TIMEOUT, &inbox)
                .await
                .map_err(|_| unavailable())?;
            // Connecting may have waited for the broker while the user signed out.
            if authenticate()? != person {
                return Err(unauthenticated());
            }
            let subject = format!("{tenant}.model_access.v1.{person}.{method}");
            let request = async_nats::Request::new().payload(body.into()).timeout(Some(timeout));
            let reply = client.send_request(subject, request).await.map_err(|_| unavailable())?;
            decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).map_err(fault)
        };
        let result = tokio::time::timeout(timeout, request).await;
        if authenticate()? != person {
            return Err(unauthenticated());
        }
        result.map_err(|_| unavailable())?
    }

    async fn status(&self, ctx: RequestContext, query: Query) -> ServiceResult<View> {
        if !connection_status::valid_scope(&query.parent_node_id, &query.connection_id) {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid connection status request",
            ));
        }
        let view: View = self
            .request(
                ctx,
                "ProviderConnectionStatusService.GetConnectionStatus",
                query.encode_to_vec(),
                NATS_TIMEOUT,
            )
            .await?;
        if !connection_status::matches(&query, &view) {
            return Err(ConnectError::new(ErrorCode::DataLoss, "unexpected connection status"));
        }
        Response::ok(view)
    }

    async fn register(&self, ctx: RequestContext, request: Registration) -> ServiceResult<Registered> {
        if registration::parse(&request).is_none() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid registration command",
            ));
        }
        let confirmation: Registered = self
            .request(
                ctx,
                "ProviderRegistrationService.RegisterConnection",
                request.encode_to_vec(),
                Duration::from_secs(40),
            )
            .await?;
        if !registration::matches(&request, &confirmation) {
            return Err(ConnectError::new(
                ErrorCode::DataLoss,
                "unexpected registration confirmation",
            ));
        }
        Response::ok(confirmation)
    }

    async fn validate(&self, ctx: RequestContext, request: Validation) -> ServiceResult<Validated> {
        if validation::parse(&request).is_none() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid validation command",
            ));
        }
        let confirmation: Validated = self
            .request(
                ctx,
                "ProviderValidationService.ValidateConnection",
                request.encode_to_vec(),
                Duration::from_secs(40),
            )
            .await?;
        if !validation::matches(&request, &confirmation) {
            return Err(ConnectError::new(
                ErrorCode::DataLoss,
                "unexpected validation confirmation",
            ));
        }
        Response::ok(confirmation)
    }

    async fn activate(&self, ctx: RequestContext, request: Activation) -> ServiceResult<Activated> {
        if activation::parse(&request).is_none() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid activation command",
            ));
        }
        let confirmation: Activated = self
            .request(
                ctx,
                "ProviderActivationService.ActivateConnection",
                request.encode_to_vec(),
                Duration::from_secs(40),
            )
            .await?;
        if !activation::matches(&request, &confirmation) {
            return Err(ConnectError::new(
                ErrorCode::DataLoss,
                "unexpected activation confirmation",
            ));
        }
        Response::ok(confirmation)
    }

    async fn revoke(&self, ctx: RequestContext, request: Revocation) -> ServiceResult<Revoked> {
        if revocation::parse(&request).is_none() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid revocation command",
            ));
        }
        let confirmation: Revoked = self
            .request(
                ctx,
                "ProviderRevocationService.RevokeConnection",
                request.encode_to_vec(),
                Duration::from_secs(40),
            )
            .await?;
        if !revocation::matches(&request, &confirmation) {
            return Err(ConnectError::new(
                ErrorCode::DataLoss,
                "unexpected revocation confirmation",
            ));
        }
        Response::ok(confirmation)
    }

    async fn enroll(&self, ctx: RequestContext, request: Enrollment) -> ServiceResult<Confirmation> {
        if !(1..=256).contains(&request.parent_node_id.len()) || !valid_reference(&request.secret_ref) {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid enrollment request",
            ));
        }
        let confirmation: Confirmation = self
            .request(
                ctx,
                "ProviderEnrollmentService.EnrollApprovedCredential",
                request.encode_to_vec(),
                Duration::from_secs(40),
            )
            .await?;
        if confirmation.secret_ref != request.secret_ref {
            return Err(ConnectError::new(
                ErrorCode::DataLoss,
                "unexpected enrollment reference",
            ));
        }
        Response::ok(confirmation)
    }

    async fn list(&self, ctx: RequestContext, query: Lookup) -> ServiceResult<References> {
        let references: References = self
            .request(
                ctx,
                "ProviderCredentialService.ListEligibleCredentials",
                query.encode_to_vec(),
                NATS_TIMEOUT,
            )
            .await?;
        let mut seen = HashSet::new();
        let mut slots = HashSet::new();
        let mut connections = HashSet::new();
        let bedrock = query.provider_id == "bedrock";
        if references.credential_options.len() > 256
            || references.credential_options.iter().any(|option| {
                !bedrock
                    || !crate::connection_approval::valid_reference(&option.secret_ref)
                    || !crate::connection_approval::valid_name(&option.display_name)
                    || !connection_status::valid_scope(&query.parent_node_id, &option.connection_id)
                    || option.served_model != trogon_provider_gateway::provider_connection::bedrock::MODEL
                    || !slots.insert(&option.secret_ref)
                    || !connections.insert(&option.connection_id)
            })
            || references.secret_refs.len() > 256
            || references
                .secret_refs
                .iter()
                .any(|id| !valid_reference(id) || !seen.insert(id) || (bedrock && !slots.contains(id)))
        {
            return Err(ConnectError::new(
                ErrorCode::DataLoss,
                "invalid credential directory response",
            ));
        }
        Response::ok(references)
    }
}
