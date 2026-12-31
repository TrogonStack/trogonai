//! Protobuf NATS micro request/reply service for the Rex adapter.

mod admission;
mod fault;
mod handler;
mod mapping;

use std::sync::Arc;

use async_nats::Client;
use grpc_nats_micro::{
    DiscoveryMetadata, DiscoveryMetadataInput, MethodName, MethodNameInput, NamedAdmittedEndpoint, ServeError,
    ServerSubjectPattern, ServiceDescriptor, ServiceName, ServiceNameInput, ServiceVersion, ServiceVersionInput,
};
use trogonai_base_proto::trogon::nats::micro::v1alpha1::{ContentType, ServiceOptions};

use crate::authorizer::Authorizer;
use crate::constants::MICRO_SERVICE_NAME;
use crate::projection::Projection;
use crate::rex_client::RexClient;
use crate::subjects::{AdapterMethod, HostAlias};

/// Discovery and status identity for one adapter instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RexAdapterServiceConfig {
    pub host_alias: HostAlias,
    pub rex_host_id: String,
    pub rex_instance_id: String,
    pub rex_version: String,
    pub api_revision: u32,
    pub api_min_revision: u32,
    pub api_server_revision: u32,
    pub adapter_version: String,
    pub supported_methods: Vec<String>,
}

impl RexAdapterServiceConfig {
    pub fn new(
        host_alias: HostAlias,
        rex_host_id: impl Into<String>,
        rex_instance_id: impl Into<String>,
        rex_version: impl Into<String>,
        api_revision: u32,
    ) -> Self {
        Self {
            host_alias,
            rex_host_id: rex_host_id.into(),
            rex_instance_id: rex_instance_id.into(),
            rex_version: rex_version.into(),
            api_revision,
            api_min_revision: api_revision,
            api_server_revision: api_revision,
            adapter_version: env!("CARGO_PKG_VERSION").to_owned(),
            supported_methods: AdapterMethod::ALL
                .into_iter()
                .map(|method| method.as_str().to_owned())
                .collect(),
        }
    }

    #[must_use]
    pub fn with_api_revisions(mut self, api_min_revision: u32, api_server_revision: u32) -> Self {
        self.api_min_revision = api_min_revision;
        self.api_server_revision = api_server_revision;
        self
    }

    #[must_use]
    pub fn with_adapter_version(mut self, version: impl Into<String>) -> Self {
        self.adapter_version = version.into();
        self
    }

    #[must_use]
    pub fn with_supported_methods(mut self, methods: Vec<String>) -> Self {
        self.supported_methods = methods;
        self
    }

    fn service_metadata(&self) -> Result<DiscoveryMetadata, ServiceError> {
        DiscoveryMetadata::from_input(&DiscoveryMetadataInput::new([
            ("host_alias", self.host_alias.to_string()),
            ("host_id", self.rex_host_id.clone()),
            ("rex_instance_id", self.rex_instance_id.clone()),
            ("rex_version", self.rex_version.clone()),
            ("api_revision", self.api_revision.to_string()),
            ("api_min_revision", self.api_min_revision.to_string()),
            ("api_server_revision", self.api_server_revision.to_string()),
            ("adapter_version", self.adapter_version.clone()),
        ]))
        .map_err(|error| ServiceError::Setup(error.to_string()))
    }
}

pub struct RexAdapterService {
    pub config: RexAdapterServiceConfig,
    pub rex_client: Arc<dyn RexClient>,
    pub projection: Arc<dyn Projection>,
    pub authorizer: Arc<dyn Authorizer>,
}

impl RexAdapterService {
    pub fn new(
        config: RexAdapterServiceConfig,
        rex_client: Arc<dyn RexClient>,
        projection: Arc<dyn Projection>,
        authorizer: Arc<dyn Authorizer>,
    ) -> Self {
        Self {
            config,
            rex_client,
            projection,
            authorizer,
        }
    }

    pub async fn serve(&self, client: &Client) -> Result<async_nats::service::Service, ServiceError> {
        let descriptor = ServiceDescriptor::new(
            ServiceName::from_input(&ServiceNameInput::new(MICRO_SERVICE_NAME))
                .map_err(|error| ServiceError::Setup(error.to_string()))?,
            ServiceVersion::from_input(&ServiceVersionInput::new(self.config.adapter_version.as_str()))
                .map_err(|error| ServiceError::Setup(error.to_string()))?,
        )
        .with_description("Exposes one Rex terminal server over NATS")
        .with_metadata(self.config.service_metadata()?);

        let mut endpoints = Vec::new();
        for method in AdapterMethod::ALL {
            for pattern in method.subscription_patterns(&self.config.host_alias) {
                let target = target_form(&pattern);
                let endpoint_name = if method == AdapterMethod::GetStateSnapshot && target == "session" {
                    format!("{}Session", method.as_str())
                } else {
                    method.as_str().to_owned()
                };
                let metadata = DiscoveryMetadata::from_input(&DiscoveryMetadataInput::new([
                    ("method", method.as_str().to_owned()),
                    ("target", target.to_owned()),
                ]))
                .map_err(|error| ServiceError::Setup(error.to_string()))?;
                endpoints.push(NamedAdmittedEndpoint {
                    method_name: MethodName::from_input(&MethodNameInput::new(endpoint_name.as_str()))
                        .map_err(|error| ServiceError::Setup(error.to_string()))?,
                    metadata,
                    subject: ServerSubjectPattern::new(&pattern)
                        .map_err(|error| ServiceError::Setup(error.to_string()))?,
                    admission: Box::new(admission::RexAdmission {
                        method,
                        config: self.config.clone(),
                        rex_client: self.rex_client.clone(),
                        projection: self.projection.clone(),
                        authorizer: self.authorizer.clone(),
                    }),
                });
            }
        }

        Ok(grpc_nats_micro::serve_named_admitted(
            client,
            &descriptor,
            ServiceOptions {
                content_type: ContentType::CONTENT_TYPE_PROTOBUF.into(),
                ..Default::default()
            },
            endpoints,
        )
        .await?)
    }
}

pub async fn serve(
    client: &Client,
    config: RexAdapterServiceConfig,
    rex_client: Arc<dyn RexClient>,
    projection: Arc<dyn Projection>,
    authorizer: Arc<dyn Authorizer>,
) -> Result<async_nats::service::Service, ServiceError> {
    RexAdapterService::new(config, rex_client, projection, authorizer)
        .serve(client)
        .await
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("RexAdapter service is not implemented")]
    NotImplemented,
    #[error("RexAdapter service setup failed: {0}")]
    Setup(String),
    #[error(transparent)]
    Serve(#[from] ServeError),
}

fn target_form(subject: &str) -> &'static str {
    if subject.contains(".session.*.") {
        "session"
    } else if subject.contains(".window.*.") {
        "window"
    } else if subject.contains(".block.*.") {
        "block"
    } else {
        "host"
    }
}
