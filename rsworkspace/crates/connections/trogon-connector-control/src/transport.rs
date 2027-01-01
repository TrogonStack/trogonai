//! NATS micro bindings for Connector administration and control.
//!
//! The composition root supplies authentication and the concrete service
//! implementations; this module owns only method registration and dispatch.

use trogonai_base_proto::google::rpc::Code;

use std::sync::Arc;

use async_trait::async_trait;
use buffa::{Enumeration as _, Message};
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointAdmission, EndpointHandler, MethodName, MethodNameInput,
    NamedAdmittedEndpoint, RequestMetadata, ServerSubjectPattern, ServiceDescriptor, ServiceFault, ServiceName,
    ServiceNameInput, ServiceVersion, ServiceVersionInput,
};
use trogonai_connections_proto::administration::v1alpha1 as admin_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_connections_proto::resources::v1alpha1 as resources_v1;

use crate::admin::{AdminAuthorizer, AdminRequestStore, AdminStore, ProviderAdministration};
use crate::admin::{AdminContext, AdminError};
use crate::admin_requests::AdminMutationStore;
use crate::connection_control::{
    AuthorizationStatusStore, ConnectionAuthorizer, ConnectionCommandRecovery, ConnectionControl,
    ConnectionControlError, ConnectionControlStore, ConnectionStatusListing,
};
use crate::control_wire::ControlWire;
use crate::onboarding::GrantProvisioning;
use crate::onboarding::{OnboardingStore, QualificationClient};

pub trait RequestAuthenticator: Send + Sync {
    fn authenticate(&self, metadata: RequestMetadata<'_>) -> Result<AdminContext, ServiceFault>;
}

pub struct DenyAnonymous;

impl RequestAuthenticator for DenyAnonymous {
    fn authenticate(&self, _metadata: RequestMetadata<'_>) -> Result<AdminContext, ServiceFault> {
        Err(ServiceFault::invalid_argument("unauthenticated"))
    }
}

#[async_trait]
pub trait ProviderConfigurationApi: Send + Sync {
    async fn publish_connector_release(
        &self,
        context: AdminContext,
        request: admin_v1::PublishConnectorReleaseRequest,
    ) -> Result<admin_v1::PublishConnectorReleaseResponse, AdminError>;
    async fn get_connector_release(
        &self,
        context: AdminContext,
        request: resources_v1::GetConnectorReleaseRequest,
    ) -> Result<resources_v1::GetConnectorReleaseResponse, AdminError>;
    async fn list_connector_releases(
        &self,
        context: AdminContext,
        request: resources_v1::ListConnectorReleasesRequest,
    ) -> Result<resources_v1::ListConnectorReleasesResponse, AdminError>;
    async fn change_connector_release_standing(
        &self,
        context: AdminContext,
        request: admin_v1::ChangeConnectorReleaseStandingRequest,
    ) -> Result<admin_v1::ChangeConnectorReleaseStandingResponse, AdminError>;
    async fn create_provider_app(
        &self,
        context: AdminContext,
        request: admin_v1::CreateProviderAppRequest,
    ) -> Result<admin_v1::CreateProviderAppResponse, AdminError>;
    async fn update_provider_app(
        &self,
        context: AdminContext,
        request: admin_v1::UpdateProviderAppRequest,
    ) -> Result<admin_v1::UpdateProviderAppResponse, AdminError>;
    async fn get_provider_app(
        &self,
        context: AdminContext,
        request: resources_v1::GetProviderAppRequest,
    ) -> Result<admin_v1::GetProviderAppResponse, AdminError>;
    async fn list_provider_apps(
        &self,
        context: AdminContext,
        request: resources_v1::ListProviderAppsRequest,
    ) -> Result<admin_v1::ListProviderAppsResponse, AdminError>;
}

#[async_trait]
impl<S, A, R> ProviderConfigurationApi for ProviderAdministration<S, A, R>
where
    S: AdminStore + Send + Sync,
    A: AdminAuthorizer + Send + Sync,
    R: AdminMutationStore + Send + Sync,
{
    async fn publish_connector_release(
        &self,
        context: AdminContext,
        request: admin_v1::PublishConnectorReleaseRequest,
    ) -> Result<admin_v1::PublishConnectorReleaseResponse, AdminError> {
        ProviderAdministration::publish_connector_release(self, &context, request).await
    }

    async fn get_connector_release(
        &self,
        context: AdminContext,
        request: resources_v1::GetConnectorReleaseRequest,
    ) -> Result<resources_v1::GetConnectorReleaseResponse, AdminError> {
        ProviderAdministration::get_connector_release(self, &context, request).await
    }

    async fn list_connector_releases(
        &self,
        context: AdminContext,
        request: resources_v1::ListConnectorReleasesRequest,
    ) -> Result<resources_v1::ListConnectorReleasesResponse, AdminError> {
        ProviderAdministration::list_connector_releases(self, &context, request).await
    }

    async fn change_connector_release_standing(
        &self,
        context: AdminContext,
        request: admin_v1::ChangeConnectorReleaseStandingRequest,
    ) -> Result<admin_v1::ChangeConnectorReleaseStandingResponse, AdminError> {
        ProviderAdministration::change_connector_release_standing(self, &context, request).await
    }

    async fn create_provider_app(
        &self,
        context: AdminContext,
        request: admin_v1::CreateProviderAppRequest,
    ) -> Result<admin_v1::CreateProviderAppResponse, AdminError> {
        ProviderAdministration::create_provider_app(self, &context, request).await
    }

    async fn update_provider_app(
        &self,
        context: AdminContext,
        request: admin_v1::UpdateProviderAppRequest,
    ) -> Result<admin_v1::UpdateProviderAppResponse, AdminError> {
        ProviderAdministration::update_provider_app(self, &context, request).await
    }

    async fn get_provider_app(
        &self,
        context: AdminContext,
        request: resources_v1::GetProviderAppRequest,
    ) -> Result<admin_v1::GetProviderAppResponse, AdminError> {
        ProviderAdministration::get_provider_app(self, &context, request).await
    }

    async fn list_provider_apps(
        &self,
        context: AdminContext,
        request: resources_v1::ListProviderAppsRequest,
    ) -> Result<admin_v1::ListProviderAppsResponse, AdminError> {
        ProviderAdministration::list_provider_apps(self, &context, request).await
    }
}

#[async_trait]
pub trait ConnectionControlApi: Send + Sync {
    async fn provision_grant_connection(
        &self,
        context: AdminContext,
        request: control_v1::ProvisionGrantConnectionRequest,
    ) -> Result<control_v1::ProvisionGrantConnectionResponse, AdminError>;
    async fn get_control_request(
        &self,
        context: AdminContext,
        request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, AdminError>;
}

#[async_trait]
impl<S, Q, R> ConnectionControlApi for GrantProvisioning<S, Q, R>
where
    S: OnboardingStore + Send + Sync,
    Q: QualificationClient + Send + Sync,
    R: AdminRequestStore + Send + Sync,
{
    async fn provision_grant_connection(
        &self,
        context: AdminContext,
        request: control_v1::ProvisionGrantConnectionRequest,
    ) -> Result<control_v1::ProvisionGrantConnectionResponse, AdminError> {
        GrantProvisioning::provision_grant_connection(self, &context, request).await
    }

    async fn get_control_request(
        &self,
        context: AdminContext,
        request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, AdminError> {
        GrantProvisioning::get_control_request(self, &context, request).await
    }
}

#[async_trait]
pub trait ConnectionStatusApi: Send + Sync {
    async fn get_connection_status(
        &self,
        context: AdminContext,
        request: control_v1::GetConnectionStatusRequest,
    ) -> Result<control_v1::GetConnectionStatusResponse, ConnectionControlError>;

    async fn get_authorization_status(
        &self,
        _context: AdminContext,
        _request: control_v1::GetAuthorizationStatusRequest,
    ) -> Result<control_v1::GetAuthorizationStatusResponse, ConnectionControlError> {
        Err(ConnectionControlError::UnsupportedMethod)
    }

    async fn list_connection_statuses(
        &self,
        _context: AdminContext,
        _request: control_v1::ListConnectionStatusesRequest,
    ) -> Result<control_v1::ListConnectionStatusesResponse, ConnectionControlError> {
        Err(ConnectionControlError::UnsupportedMethod)
    }

    async fn disconnect(
        &self,
        _context: AdminContext,
        _request: control_v1::DisconnectRequest,
    ) -> Result<control_v1::DisconnectResponse, ConnectionControlError> {
        Err(ConnectionControlError::UnsupportedMethod)
    }

    async fn start_connect(
        &self,
        _context: AdminContext,
        _request: control_v1::StartConnectRequest,
    ) -> Result<control_v1::StartConnectResponse, ConnectionControlError> {
        Err(ConnectionControlError::UnsupportedMethod)
    }

    async fn reconnect(
        &self,
        _context: AdminContext,
        _request: control_v1::ReconnectRequest,
    ) -> Result<control_v1::ReconnectResponse, ConnectionControlError> {
        Err(ConnectionControlError::UnsupportedMethod)
    }

    async fn cancel_connect(
        &self,
        _context: AdminContext,
        _request: control_v1::CancelConnectRequest,
    ) -> Result<control_v1::CancelConnectResponse, ConnectionControlError> {
        Err(ConnectionControlError::UnsupportedMethod)
    }

    async fn get_control_request(
        &self,
        _context: AdminContext,
        _request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, ConnectionControlError> {
        Err(ConnectionControlError::UnsupportedMethod)
    }
}

#[async_trait]
impl<S, A, R> ConnectionStatusApi for ConnectionControl<S, A, R>
where
    S: ConnectionControlStore + ConnectionCommandRecovery + AuthorizationStatusStore + ConnectionStatusListing,
    A: ConnectionAuthorizer,
    R: AdminMutationStore + Send + Sync,
{
    async fn get_connection_status(
        &self,
        context: AdminContext,
        request: control_v1::GetConnectionStatusRequest,
    ) -> Result<control_v1::GetConnectionStatusResponse, ConnectionControlError> {
        ConnectionControl::get_connection_status(self, &context, request).await
    }

    async fn get_authorization_status(
        &self,
        context: AdminContext,
        request: control_v1::GetAuthorizationStatusRequest,
    ) -> Result<control_v1::GetAuthorizationStatusResponse, ConnectionControlError> {
        ConnectionControl::get_authorization_status(self, &context, request).await
    }

    async fn list_connection_statuses(
        &self,
        context: AdminContext,
        request: control_v1::ListConnectionStatusesRequest,
    ) -> Result<control_v1::ListConnectionStatusesResponse, ConnectionControlError> {
        ConnectionControl::list_connection_statuses(self, &context, request).await
    }

    async fn disconnect(
        &self,
        context: AdminContext,
        request: control_v1::DisconnectRequest,
    ) -> Result<control_v1::DisconnectResponse, ConnectionControlError> {
        ConnectionControl::disconnect(self, &context, request).await
    }

    async fn start_connect(
        &self,
        context: AdminContext,
        request: control_v1::StartConnectRequest,
    ) -> Result<control_v1::StartConnectResponse, ConnectionControlError> {
        ConnectionControl::start_connect(self, &context, request).await
    }

    async fn reconnect(
        &self,
        context: AdminContext,
        request: control_v1::ReconnectRequest,
    ) -> Result<control_v1::ReconnectResponse, ConnectionControlError> {
        ConnectionControl::reconnect(self, &context, request).await
    }

    async fn cancel_connect(
        &self,
        context: AdminContext,
        request: control_v1::CancelConnectRequest,
    ) -> Result<control_v1::CancelConnectResponse, ConnectionControlError> {
        ConnectionControl::cancel_connect(self, &context, request).await
    }

    async fn get_control_request(
        &self,
        context: AdminContext,
        request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, ConnectionControlError> {
        ConnectionControl::get_control_request(self, &context, request).await
    }
}

fn fault(error: AdminError) -> ServiceFault {
    let (code, reason, message) = match error {
        AdminError::InvalidArgument(_)
        | AdminError::PageCursor(crate::PageCursorError::InvalidToken | crate::PageCursorError::Expired) => (
            Code::INVALID_ARGUMENT,
            control_v1::ControlFailureReason::InvalidArgument,
            "invalid request",
        ),
        AdminError::PermissionDenied => (
            Code::PERMISSION_DENIED,
            control_v1::ControlFailureReason::PermissionDenied,
            "permission denied",
        ),
        AdminError::ResourceNotAvailable => (
            Code::NOT_FOUND,
            control_v1::ControlFailureReason::ResourceNotAvailable,
            "resource not available",
        ),
        AdminError::RevisionConflict => (
            Code::ABORTED,
            control_v1::ControlFailureReason::RevisionConflict,
            "revision conflict",
        ),
        AdminError::IdempotencyConflict => (
            Code::ABORTED,
            control_v1::ControlFailureReason::IdempotencyConflict,
            "idempotency conflict",
        ),
        AdminError::RequestExpired => (
            Code::FAILED_PRECONDITION,
            control_v1::ControlFailureReason::RequestExpired,
            "request expired",
        ),
        AdminError::OutcomeUnknown => (
            Code::UNKNOWN,
            control_v1::ControlFailureReason::OutcomeUnknown,
            "mutation outcome is unknown",
        ),
        AdminError::Unavailable(_) => (
            Code::UNAVAILABLE,
            control_v1::ControlFailureReason::Unavailable,
            "service unavailable",
        ),
        AdminError::Internal(_) | AdminError::PageCursor(_) => (
            Code::INTERNAL,
            control_v1::ControlFailureReason::Unavailable,
            "internal failure",
        ),
    };
    control_fault(code, reason, message)
}

fn connection_fault(error: ConnectionControlError) -> ServiceFault {
    if matches!(
        error,
        ConnectionControlError::PermissionDenied | ConnectionControlError::ResourceNotAvailable
    ) {
        return control_fault(
            trogonai_base_proto::google::rpc::Code::NOT_FOUND,
            control_v1::ControlFailureReason::ResourceNotAvailable,
            "resource not available",
        );
    }
    let message = match error {
        ConnectionControlError::InvalidArgument(_) => "invalid request",
        ConnectionControlError::OwnerKindNotEnabled => "owner kind is not enabled",
        _ => "connection control failure",
    };
    control_fault(error.canonical_code(), error.failure_reason(), message)
}

fn collection_fault(error: ConnectionControlError) -> ServiceFault {
    if matches!(error, ConnectionControlError::PermissionDenied) {
        return control_fault(
            trogonai_base_proto::google::rpc::Code::PERMISSION_DENIED,
            control_v1::ControlFailureReason::PermissionDenied,
            "permission denied",
        );
    }
    connection_fault(error)
}

fn creation_fault(error: ConnectionControlError) -> ServiceFault {
    if matches!(error, ConnectionControlError::PermissionDenied) {
        return control_fault(
            trogonai_base_proto::google::rpc::Code::PERMISSION_DENIED,
            control_v1::ControlFailureReason::PermissionDenied,
            "permission denied",
        );
    }
    connection_fault(error)
}

fn control_fault(
    code: trogonai_base_proto::google::rpc::Code,
    reason: control_v1::ControlFailureReason,
    message: &str,
) -> ServiceFault {
    let failure = control_v1::ControlFailure {
        reason: reason.into(),
        retry_after: Default::default(),
    };
    let status = trogonai_base_proto::google::rpc::Status {
        code: code.to_i32(),
        message: message.to_owned(),
        details: vec![buffa_types::google::protobuf::Any::pack(
            &failure,
            control_v1::ControlFailure::TYPE_URL,
        )],
    };
    ServiceFault::new(status).unwrap_or_else(|_| ServiceFault::internal(message))
}

fn encode<T: Message + serde::Serialize>(value: &T, content_type: ContentType) -> Result<Vec<u8>, ServiceFault> {
    let bytes = content_type
        .encode(value)
        .map_err(|_| ServiceFault::internal("response encoding failed"))?;
    if bytes.len() > 1024 * 1024 {
        return Err(ServiceFault::internal("control response exceeds its wire limit"));
    }
    Ok(bytes)
}

#[derive(Clone, Copy)]
enum AdminMethod {
    PublishRelease,
    GetRelease,
    ListReleases,
    ChangeStanding,
    CreateApp,
    UpdateApp,
    GetApp,
    ListApps,
}

struct AdminEndpoint<A> {
    api: Arc<A>,
    context: AdminContext,
    method: AdminMethod,
    wire: Arc<ControlWire>,
}

impl<A: ProviderConfigurationApi + 'static> EndpointHandler for AdminEndpoint<A> {
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            match self.method {
                AdminMethod::PublishRelease => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .api
                        .publish_connector_release(self.context.clone(), request)
                        .await
                        .map_err(fault)?;
                    encode(&response, content_type)
                }
                AdminMethod::GetRelease => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .api
                        .get_connector_release(self.context.clone(), request)
                        .await
                        .map_err(fault)?;
                    encode(&response, content_type)
                }
                AdminMethod::ListReleases => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .api
                        .list_connector_releases(self.context.clone(), request)
                        .await
                        .map_err(fault)?;
                    encode(&response, content_type)
                }
                AdminMethod::ChangeStanding => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .api
                        .change_connector_release_standing(self.context.clone(), request)
                        .await
                        .map_err(fault)?;
                    encode(&response, content_type)
                }
                AdminMethod::CreateApp => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .api
                        .create_provider_app(self.context.clone(), request)
                        .await
                        .map_err(fault)?;
                    encode(&response, content_type)
                }
                AdminMethod::UpdateApp => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .api
                        .update_provider_app(self.context.clone(), request)
                        .await
                        .map_err(fault)?;
                    encode(&response, content_type)
                }
                AdminMethod::GetApp => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .api
                        .get_provider_app(self.context.clone(), request)
                        .await
                        .map_err(fault)?;
                    encode(&response, content_type)
                }
                AdminMethod::ListApps => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .api
                        .list_provider_apps(self.context.clone(), request)
                        .await
                        .map_err(fault)?;
                    encode(&response, content_type)
                }
            }
        })
    }
}

#[derive(Clone, Copy)]
enum ControlMethod {
    StartConnect,
    ProvisionGrantConnection,
    Reconnect,
    Disconnect,
    CancelConnect,
    GetAuthorizationStatus,
    GetControlRequest,
    GetConnectionStatus,
    ListConnectionStatuses,
}

struct ControlEndpoint<A, S> {
    api: Arc<A>,
    status_api: Arc<S>,
    context: AdminContext,
    wire: Arc<ControlWire>,
    method: ControlMethod,
}

impl<A: ConnectionControlApi + 'static, S: ConnectionStatusApi + 'static> EndpointHandler for ControlEndpoint<A, S> {
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            match self.method {
                ControlMethod::ProvisionGrantConnection => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .api
                        .provision_grant_connection(self.context.clone(), request)
                        .await
                        .map_err(fault)?;
                    encode(&response, content_type)
                }
                ControlMethod::GetControlRequest => {
                    let request: control_v1::GetControlRequestRequest =
                        self.wire.decode(request_bytes, content_type)?;
                    let response =
                        if request.action.as_known() == Some(control_v1::ControlAction::ProvisionGrantConnection) {
                            self.api
                                .get_control_request(self.context.clone(), request)
                                .await
                                .map_err(fault)?
                        } else {
                            self.status_api
                                .get_control_request(self.context.clone(), request)
                                .await
                                .map_err(connection_fault)?
                        };
                    encode(&response, content_type)
                }
                ControlMethod::StartConnect => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .status_api
                        .start_connect(self.context.clone(), request)
                        .await
                        .map_err(creation_fault)?;
                    encode(&response, content_type)
                }
                ControlMethod::Reconnect => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .status_api
                        .reconnect(self.context.clone(), request)
                        .await
                        .map_err(connection_fault)?;
                    encode(&response, content_type)
                }
                ControlMethod::Disconnect => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .status_api
                        .disconnect(self.context.clone(), request)
                        .await
                        .map_err(connection_fault)?;
                    encode(&response, content_type)
                }
                ControlMethod::CancelConnect => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .status_api
                        .cancel_connect(self.context.clone(), request)
                        .await
                        .map_err(connection_fault)?;
                    encode(&response, content_type)
                }
                ControlMethod::GetAuthorizationStatus => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .status_api
                        .get_authorization_status(self.context.clone(), request)
                        .await
                        .map_err(connection_fault)?;
                    encode(&response, content_type)
                }
                ControlMethod::GetConnectionStatus => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .status_api
                        .get_connection_status(self.context.clone(), request)
                        .await
                        .map_err(connection_fault)?;
                    encode(&response, content_type)
                }
                ControlMethod::ListConnectionStatuses => {
                    let request = self.wire.decode(request_bytes, content_type)?;
                    let response = self
                        .status_api
                        .list_connection_statuses(self.context.clone(), request)
                        .await
                        .map_err(collection_fault)?;
                    encode(&response, content_type)
                }
            }
        })
    }
}

struct AdminAdmission<A, Auth> {
    api: Arc<A>,
    authenticator: Arc<Auth>,
    method: AdminMethod,
    wire: Arc<ControlWire>,
}

impl<A, Auth> EndpointAdmission for AdminAdmission<A, Auth>
where
    A: ProviderConfigurationApi + 'static,
    Auth: RequestAuthenticator + 'static,
{
    fn admit(&self, metadata: RequestMetadata<'_>) -> Option<Box<dyn EndpointHandler + '_>> {
        let context = self.authenticator.authenticate(metadata).ok()?;
        Some(Box::new(AdminEndpoint {
            api: self.api.clone(),
            context,
            method: self.method,
            wire: self.wire.clone(),
        }))
    }
}

struct ControlAdmission<A, S, Auth> {
    api: Arc<A>,
    status_api: Arc<S>,
    authenticator: Arc<Auth>,
    wire: Arc<ControlWire>,
    method: ControlMethod,
}

impl<A, S, Auth> EndpointAdmission for ControlAdmission<A, S, Auth>
where
    A: ConnectionControlApi + 'static,
    S: ConnectionStatusApi + 'static,
    Auth: RequestAuthenticator + 'static,
{
    fn admit(&self, metadata: RequestMetadata<'_>) -> Option<Box<dyn EndpointHandler + '_>> {
        let context = self.authenticator.authenticate(metadata).ok()?;
        Some(Box::new(ControlEndpoint {
            api: self.api.clone(),
            status_api: self.status_api.clone(),
            context,
            wire: self.wire.clone(),
            method: self.method,
        }))
    }
}

fn method(name: &str) -> Result<MethodName, grpc_nats_micro::MethodNameError> {
    MethodName::from_input(&MethodNameInput::new(name))
}

fn subject(prefix: &str, pattern: &str) -> Result<ServerSubjectPattern, grpc_nats_micro::ServerSubjectPatternError> {
    ServerSubjectPattern::new(&format!("{prefix}.{pattern}"))
}

pub async fn serve_provider_configuration<A, Auth>(
    client: &async_nats::Client,
    subject_prefix: &str,
    api: Arc<A>,
    authenticator: Arc<Auth>,
) -> Result<async_nats::service::Service, grpc_nats_micro::ServeError>
where
    A: ProviderConfigurationApi + 'static,
    Auth: RequestAuthenticator + 'static,
{
    let wire = Arc::new(ControlWire::new().map_err(|error| grpc_nats_micro::ServeError::Start(Box::new(error)))?);
    let descriptor = ServiceDescriptor::new(
        ServiceName::from_input(&ServiceNameInput::new("ProviderConfigurationService"))
            .map_err(|error| grpc_nats_micro::ServeError::Start(Box::new(error)))?,
        ServiceVersion::from_input(&ServiceVersionInput::new("0.1.0"))
            .map_err(|error| grpc_nats_micro::ServeError::Start(Box::new(error)))?,
    );
    let entries = [
        ("PublishConnectorRelease", AdminMethod::PublishRelease),
        ("GetConnectorRelease", AdminMethod::GetRelease),
        ("ListConnectorReleases", AdminMethod::ListReleases),
        ("ChangeConnectorReleaseStanding", AdminMethod::ChangeStanding),
        ("CreateProviderApp", AdminMethod::CreateApp),
        ("UpdateProviderApp", AdminMethod::UpdateApp),
        ("GetProviderApp", AdminMethod::GetApp),
        ("ListProviderApps", AdminMethod::ListApps),
    ];
    let mut endpoints = Vec::new();
    for (name, method_kind) in entries {
        endpoints.push(NamedAdmittedEndpoint {
            method_name: method(name).map_err(|error| grpc_nats_micro::ServeError::Start(Box::new(error)))?,
            metadata: DiscoveryMetadata::default(),
            subject: subject(subject_prefix, &format!("ProviderConfigurationService.{name}"))
                .map_err(|error| grpc_nats_micro::ServeError::Start(Box::new(error)))?,
            admission: Box::new(AdminAdmission {
                api: api.clone(),
                authenticator: authenticator.clone(),
                method: method_kind,
                wire: wire.clone(),
            }),
        });
    }
    grpc_nats_micro::serve_named_admitted(
        client,
        &descriptor,
        trogonai_base_proto::trogon::nats::micro::v1alpha1::ServiceOptions {
            content_type: trogonai_base_proto::trogon::nats::micro::v1alpha1::ContentType::CONTENT_TYPE_PROTOBUF.into(),
            ..Default::default()
        },
        endpoints,
    )
    .await
}

pub async fn serve_connection_control<A, S, Auth>(
    client: &async_nats::Client,
    subject_prefix: &str,
    api: Arc<A>,
    status_api: Arc<S>,
    authenticator: Arc<Auth>,
) -> Result<async_nats::service::Service, grpc_nats_micro::ServeError>
where
    A: ConnectionControlApi + 'static,
    S: ConnectionStatusApi + 'static,
    Auth: RequestAuthenticator + 'static,
{
    let wire = Arc::new(ControlWire::new().map_err(|error| grpc_nats_micro::ServeError::Start(Box::new(error)))?);
    let descriptor = ServiceDescriptor::new(
        ServiceName::from_input(&ServiceNameInput::new("ConnectionControlService"))
            .map_err(|error| grpc_nats_micro::ServeError::Start(Box::new(error)))?,
        ServiceVersion::from_input(&ServiceVersionInput::new("0.1.0"))
            .map_err(|error| grpc_nats_micro::ServeError::Start(Box::new(error)))?,
    );
    let mut endpoints = Vec::new();
    for (name, method_kind) in [
        ("StartConnect", ControlMethod::StartConnect),
        ("ProvisionGrantConnection", ControlMethod::ProvisionGrantConnection),
        ("Reconnect", ControlMethod::Reconnect),
        ("Disconnect", ControlMethod::Disconnect),
        ("CancelConnect", ControlMethod::CancelConnect),
        ("GetAuthorizationStatus", ControlMethod::GetAuthorizationStatus),
        ("GetControlRequest", ControlMethod::GetControlRequest),
        ("GetConnectionStatus", ControlMethod::GetConnectionStatus),
        ("ListConnectionStatuses", ControlMethod::ListConnectionStatuses),
    ] {
        endpoints.push(NamedAdmittedEndpoint {
            method_name: method(name).map_err(|error| grpc_nats_micro::ServeError::Start(Box::new(error)))?,
            metadata: DiscoveryMetadata::default(),
            subject: subject(subject_prefix, &format!("ConnectionControlService.{name}"))
                .map_err(|error| grpc_nats_micro::ServeError::Start(Box::new(error)))?,
            admission: Box::new(ControlAdmission {
                api: api.clone(),
                status_api: status_api.clone(),
                authenticator: authenticator.clone(),
                wire: wire.clone(),
                method: method_kind,
            }),
        });
    }
    grpc_nats_micro::serve_named_admitted(
        client,
        &descriptor,
        trogonai_base_proto::trogon::nats::micro::v1alpha1::ServiceOptions {
            content_type: trogonai_base_proto::trogon::nats::micro::v1alpha1::ContentType::CONTENT_TYPE_PROTOBUF.into(),
            ..Default::default()
        },
        endpoints,
    )
    .await
}
