use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use axum::http::HeaderValue;
use buffa::Message;
use connectrpc::{ConnectError, ErrorCode, Limits, RequestContext, Response, Router, ServiceResult, handler_fn};
use grpc_nats_micro::{ContentType, ReplyError, status_codec::decode_reply};
use serde::de::DeserializeOwned;
use trogon_model_access::provider_connection::session_rpc;
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};
use trogon_secrets_client::TenantAccount;
use trogonai_proto::model_access::provider_management::v1alpha1::{
    ActivateConnectionRequest as Activation, ActivateConnectionResponse as Activated,
    EnrollApprovedCredentialRequest as Enrollment, EnrollApprovedCredentialResponse as Confirmation,
    GetConnectionStatusRequest as Query, GetConnectionStatusResponse as View, ListEligibleCredentialsRequest as Lookup,
    ListEligibleCredentialsResponse as References, RegisterConnectionRequest as Registration,
    RegisterConnectionResponse as Registered, RevokeConnectionRequest as Revocation,
    RevokeConnectionResponse as Revoked, RunSessionTurnRequest, RunSessionTurnResponse,
    ValidateConnectionRequest as Validation, ValidateConnectionResponse as Validated,
};
use trogonai_proto::nats_administration::administration::v1alpha1::{
    GetEnvironmentInventoryRequest as InventoryQuery, GetEnvironmentInventoryResponse as InventoryView,
};

use super::constants::{
    ACTIVATION_RPC, CREDENTIAL_RPC, ENROLLMENT_METHOD, ENROLLMENT_RPC, MAX_SESSION_REPLY_BYTES,
    NATS_ADMINISTRATION_RPC, REGISTRATION_RPC, REVOCATION_RPC, SESSION_METHOD, SESSION_RPC, SESSION_SUBJECT,
    SESSION_TIMEOUT, STATUS_RPC, VALIDATION_RPC,
};
use super::{
    Authenticator,
    authentication::{AuthenticationError, mismatch_headers},
    same_origin,
};
use crate::constants::{
    ACTIVATION_METHOD, CREDENTIAL_METHOD, MAX_CONTROL_RECORD_BYTES, NATS_TIMEOUT, REGISTRATION_METHOD,
    REVOCATION_METHOD, STATUS_METHOD, VALIDATION_METHOD,
};
use crate::{
    activation, connection_status,
    nats_administration::{self, METHOD as NATS_ADMINISTRATION_METHOD},
    registration, revocation, validation,
};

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
    auth: Authenticator,
}

impl Relay {
    pub(super) fn service(self, origin: HeaderValue, auth: Authenticator) -> Router {
        let browser = Arc::new(BrowserRelay {
            relay: self,
            origin,
            auth,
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
        let inventor = browser.clone();
        let inventory = handler_fn(move |ctx: RequestContext, query: InventoryQuery| {
            let inventor = inventor.clone();
            async move { inventor.inventory(ctx, query).await }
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
        let runner = browser.clone();
        let turn = handler_fn(move |ctx: RequestContext, request: RunSessionTurnRequest| {
            let runner = runner.clone();
            async move { runner.run_turn(ctx, request).await }
        });
        let enroll = handler_fn(move |ctx: RequestContext, request: Enrollment| {
            let browser = browser.clone();
            async move { browser.enroll(ctx, request).await }
        });
        let limits = Limits::default()
            .with_max_request_body_size(MAX_CONTROL_RECORD_BYTES as usize)
            .with_max_message_size(MAX_CONTROL_RECORD_BYTES as usize);
        Router::new()
            .route(CREDENTIAL_RPC, CREDENTIAL_METHOD, lookup)
            .with_route_limits(&format!("{CREDENTIAL_RPC}/{CREDENTIAL_METHOD}"), limits)
            .route(STATUS_RPC, STATUS_METHOD, status)
            .with_route_limits(&format!("{STATUS_RPC}/{STATUS_METHOD}"), limits)
            .route(NATS_ADMINISTRATION_RPC, NATS_ADMINISTRATION_METHOD, inventory)
            .with_route_limits(
                &format!("{NATS_ADMINISTRATION_RPC}/{NATS_ADMINISTRATION_METHOD}"),
                limits,
            )
            .route(REGISTRATION_RPC, REGISTRATION_METHOD, register)
            .with_route_limits(&format!("{REGISTRATION_RPC}/{REGISTRATION_METHOD}"), limits)
            .route(VALIDATION_RPC, VALIDATION_METHOD, validate)
            .with_route_limits(&format!("{VALIDATION_RPC}/{VALIDATION_METHOD}"), limits)
            .route(ACTIVATION_RPC, ACTIVATION_METHOD, activate)
            .with_route_limits(&format!("{ACTIVATION_RPC}/{ACTIVATION_METHOD}"), limits)
            .route(REVOCATION_RPC, REVOCATION_METHOD, revoke)
            .with_route_limits(&format!("{REVOCATION_RPC}/{REVOCATION_METHOD}"), limits)
            .route(ENROLLMENT_RPC, ENROLLMENT_METHOD, enroll)
            .with_route_limits(&format!("{ENROLLMENT_RPC}/{ENROLLMENT_METHOD}"), limits)
            .route(SESSION_RPC, SESSION_METHOD, turn)
            // Connect unary limits apply to incoming bodies and decompressed requests.
            .with_route_limits(&format!("{SESSION_RPC}/{SESSION_METHOD}"), limits)
    }
}

impl BrowserRelay {
    async fn namespaced_request<R: Message + DeserializeOwned>(
        &self,
        ctx: RequestContext,
        namespace: &'static str,
        method: &'static str,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<R, ConnectError> {
        if !same_origin(ctx.headers(), &self.origin) {
            return Err(ConnectError::new(ErrorCode::PermissionDenied, "same origin required"));
        }
        let session = self
            .auth
            .authenticate(ctx.headers())
            .await
            .map_err(|error| match error {
                AuthenticationError::Unauthorized => unauthenticated(),
                AuthenticationError::SessionChanged => {
                    ConnectError::new(ErrorCode::Aborted, "dashboard session changed").with_headers(mismatch_headers())
                }
            })?;
        let person = &session.person;
        let nats = &self.relay.nats;
        let tenant = &self.relay.tenant;
        let inbox = DottedNatsToken::new(format!("_INBOX.{tenant}.{person}")).map_err(|_| unavailable())?;
        let request = async {
            let client = connect_once_with_inbox_prefix(nats, nats.auth.clone(), NATS_TIMEOUT, &inbox)
                .await
                .map_err(|_| unavailable())?;
            // Connecting may have waited for the broker while the user signed out.
            if !session.is_live() {
                return Err(unauthenticated());
            }
            let subject = format!("{tenant}.{namespace}.v1.{person}.{method}");
            let request = async_nats::Request::new().payload(body.into()).timeout(Some(timeout));
            let reply = client.send_request(subject, request).await.map_err(|_| unavailable())?;
            if method == SESSION_SUBJECT && reply.payload.len() > MAX_SESSION_REPLY_BYTES {
                return Err(ConnectError::new(ErrorCode::DataLoss, "oversize session response"));
            }
            decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).map_err(fault)
        };
        let result = tokio::time::timeout(timeout, request).await;
        if !session.is_live() {
            return Err(unauthenticated());
        }
        result.map_err(|_| unavailable())?
    }

    async fn request<R: Message + DeserializeOwned>(
        &self,
        ctx: RequestContext,
        method: &'static str,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<R, ConnectError> {
        self.namespaced_request(ctx, "model_access", method, body, timeout)
            .await
    }

    async fn nats_request<R: Message + DeserializeOwned>(
        &self,
        ctx: RequestContext,
        method: &'static str,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<R, ConnectError> {
        self.namespaced_request(ctx, "nats", method, body, timeout).await
    }

    async fn run_turn(
        &self,
        ctx: RequestContext,
        request: RunSessionTurnRequest,
    ) -> ServiceResult<RunSessionTurnResponse> {
        if !session_rpc::valid_request(&request) {
            return Err(ConnectError::new(ErrorCode::InvalidArgument, "invalid session turn"));
        }
        let reply = self
            .request(ctx, SESSION_SUBJECT, request.encode_to_vec(), SESSION_TIMEOUT)
            .await?;
        if !session_rpc::matches(&request, &reply) {
            return Err(ConnectError::new(ErrorCode::DataLoss, "unexpected session response"));
        }
        Response::ok(reply)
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

    async fn inventory(&self, ctx: RequestContext, query: InventoryQuery) -> ServiceResult<InventoryView> {
        if !nats_administration::validate_environment_id(&query.environment_id) {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid NATS inventory request",
            ));
        }
        let view: InventoryView = self
            .nats_request(
                ctx,
                "NatsAdministrationService.GetEnvironmentInventory",
                query.encode_to_vec(),
                NATS_TIMEOUT,
            )
            .await?;
        if !nats_administration::matches_inventory(&query, &view) {
            return Err(ConnectError::new(ErrorCode::DataLoss, "unexpected NATS inventory"));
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
                    || option.served_model != trogon_model_access::provider_connection::bedrock::MODEL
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
