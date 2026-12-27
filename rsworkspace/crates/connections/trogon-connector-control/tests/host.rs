#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nkeys::XKey;
use trogon_connector_control::admin::AdminError;
use trogon_connector_control::authorization_attempts::callback_gateway::{
    CallbackIngressReply, GatewayCallbackRequest,
};
use trogon_connector_control::authorization_attempts::callback_transport::{
    CallbackHandoffHandler, CallbackReceiverXkey, RegisteredCallbackCaller, StaticCallbackCallerRegistry,
};
use trogon_connector_control::connection_control::ConnectionControlError;
use trogon_connector_control::host::{ConnectorHost, ConnectorHostBindings};
use trogon_connector_control::transport::{ConnectionControlApi, ConnectionStatusApi, DenyAnonymous};
use trogon_nats::test_support::CoreTestServer;
use trogonai_proto::connections::control::v1alpha1 as control_v1;

#[derive(Clone, Copy)]
struct TestControl;

#[async_trait]
impl ConnectionControlApi for TestControl {
    async fn provision_grant_connection(
        &self,
        _context: trogon_connector_control::admin::AdminContext,
        _request: control_v1::ProvisionGrantConnectionRequest,
    ) -> Result<control_v1::ProvisionGrantConnectionResponse, AdminError> {
        Err(AdminError::Unavailable("test host".into()))
    }

    async fn get_control_request(
        &self,
        _context: trogon_connector_control::admin::AdminContext,
        _request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, AdminError> {
        Err(AdminError::Unavailable("test host".into()))
    }
}

#[async_trait]
impl ConnectionStatusApi for TestControl {
    async fn get_connection_status(
        &self,
        _context: trogon_connector_control::admin::AdminContext,
        _request: control_v1::GetConnectionStatusRequest,
    ) -> Result<control_v1::GetConnectionStatusResponse, ConnectionControlError> {
        Err(ConnectionControlError::Unavailable("test host".into()))
    }
}

struct TestIngress;

impl CallbackHandoffHandler for TestIngress {
    async fn deliver(&self, _request: GatewayCallbackRequest) -> Option<CallbackIngressReply> {
        Some(CallbackIngressReply::Neutral)
    }
}

#[tokio::test]
async fn connector_host_binds_control_and_callback_endpoints_together() {
    let server = CoreTestServer::start().await;
    let client = async_nats::connect(server.address()).await.expect("NATS client");
    let gateway = XKey::new();
    let gateway = trogon_connector_control::authorization_attempts::callback_transport::GatewayCallbackXkey::from_seed(
        &gateway.seed().expect("gateway seed"),
    )
    .expect("gateway key");
    let receiver = XKey::new();
    let receiver = CallbackReceiverXkey::from_seed(&receiver.seed().expect("receiver seed")).expect("receiver key");
    let mut callers = StaticCallbackCallerRegistry::new();
    callers
        .insert(RegisteredCallbackCaller::new("tenant", "console", gateway.pin()).expect("caller"))
        .expect("register caller");

    let host = ConnectorHost::bind(
        client,
        ConnectorHostBindings {
            subject_prefix: "tenant.connections.v1".to_owned(),
            control_api: Arc::new(TestControl),
            status_api: Arc::new(TestControl),
            authenticator: Arc::new(DenyAnonymous),
            ingress: TestIngress,
            callers,
            receiver,
            max_callback_in_flight: 8,
        },
    )
    .await
    .expect("bind connector host");
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        host.run(async {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }),
    )
    .await
    .expect("host shutdown deadline")
    .expect("host stopped cleanly");
    assert_eq!(result, ());
}
