//! Typed clients for custody and qualification services.
//!
//! These are the handover edges: control sends sealed material or a
//! provisioning reference, and custody owns everything behind the endpoint.
//! No client exposes credential material to the caller.

use buffa::Message as _;
use grpc_nats_micro::{
    EndpointSubject, MethodName, MethodNameInput, ServiceName, ServiceNameInput, SubjectPrefix, SubjectPrefixInput,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_credential_broker_proto::material::v1alpha1 as material_v1;
use trogonai_credential_broker_proto::provisioning::v1alpha1 as provisioning_v1;

use crate::onboarding::{QualificationClient, QualificationError};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("invalid NATS route: {0}")]
    Route(String),
    #[error("request failed: {0}")]
    Transport(String),
    #[error("response decode failed: {0}")]
    Decode(String),
    #[error("service refused the request: {0}")]
    Refused(String),
}

fn endpoint(prefix: &str, service: &str, method: &str) -> Result<String, ClientError> {
    let prefix = SubjectPrefix::from_input(&SubjectPrefixInput::new(prefix))
        .map_err(|error| ClientError::Route(error.to_string()))?;
    let service = ServiceName::from_input(&ServiceNameInput::new(service))
        .map_err(|error| ClientError::Route(error.to_string()))?;
    let method =
        MethodName::from_input(&MethodNameInput::new(method)).map_err(|error| ClientError::Route(error.to_string()))?;
    Ok(EndpointSubject::new(&prefix, &service, &method)
        .map_err(|error| ClientError::Route(error.to_string()))?
        .as_str()
        .to_owned())
}

async fn request(client: &async_nats::Client, subject: String, payload: Vec<u8>) -> Result<Vec<u8>, ClientError> {
    let response = client
        .request(subject, payload.into())
        .await
        .map_err(|error| ClientError::Transport(error.to_string()))?;
    if let Some(code) = response
        .headers
        .as_ref()
        .and_then(|headers| headers.get("Nats-Service-Error-Code"))
    {
        return Err(ClientError::Refused(code.to_string()));
    }
    Ok(response.payload.to_vec())
}

#[derive(Clone)]
pub struct NatsQualificationClient {
    client: async_nats::Client,
    subject_prefix: String,
}

impl NatsQualificationClient {
    pub fn new(client: async_nats::Client, subject_prefix: impl Into<String>) -> Self {
        Self {
            client,
            subject_prefix: subject_prefix.into(),
        }
    }
}

impl QualificationClient for NatsQualificationClient {
    type Error = QualificationError;

    async fn qualify(
        &self,
        provisioning: types::ProvisioningRef,
    ) -> Result<provisioning_v1::QualificationStatus, Self::Error> {
        let subject = endpoint(
            &self.subject_prefix,
            "ConnectionQualificationService",
            "QualifyConnection",
        )
        .map_err(|error| QualificationError::Unavailable(error.to_string()))?;
        let request = provisioning_v1::QualifyConnectionRequest {
            provisioning: provisioning.into(),
        };
        let payload = request.encode_to_vec();
        let response = request_client(&self.client, subject, payload)
            .await
            .map_err(|error| QualificationError::Unavailable(error.to_string()))?;
        let response = provisioning_v1::QualifyConnectionResponse::decode_from_slice(&response)
            .map_err(|error| QualificationError::Unavailable(error.to_string()))?;
        response
            .status
            .into_option()
            .ok_or_else(|| QualificationError::Refused("missing qualification status".to_owned()))
    }

    async fn get(
        &self,
        provisioning: types::ProvisioningRef,
    ) -> Result<provisioning_v1::GetQualificationResponse, Self::Error> {
        let subject = endpoint(
            &self.subject_prefix,
            "ConnectionQualificationService",
            "GetQualification",
        )
        .map_err(|error| QualificationError::Unavailable(error.to_string()))?;
        let request = provisioning_v1::GetQualificationRequest {
            provisioning: provisioning.into(),
        };
        let response = request_client(&self.client, subject, request.encode_to_vec())
            .await
            .map_err(|error| QualificationError::Unavailable(error.to_string()))?;
        provisioning_v1::GetQualificationResponse::decode_from_slice(&response)
            .map_err(|error| QualificationError::Unavailable(error.to_string()))
    }
}

async fn request_client(
    client: &async_nats::Client,
    subject: String,
    payload: Vec<u8>,
) -> Result<Vec<u8>, ClientError> {
    request(client, subject, payload).await
}

pub trait RegistrationMaterialClient {
    type Error: std::error::Error + Send + Sync + 'static;

    fn prepare(
        &self,
        request: material_v1::PrepareRegistrationMaterialRequest,
    ) -> impl Future<Output = Result<material_v1::PrepareRegistrationMaterialResponse, Self::Error>> + Send;
    fn get_receipt(
        &self,
        request: material_v1::GetRegistrationMaterialReceiptRequest,
    ) -> impl Future<Output = Result<material_v1::GetRegistrationMaterialReceiptResponse, Self::Error>> + Send;
}

#[derive(Clone)]
pub struct NatsRegistrationMaterialClient {
    client: async_nats::Client,
    subject_prefix: String,
}

impl NatsRegistrationMaterialClient {
    pub fn new(client: async_nats::Client, subject_prefix: impl Into<String>) -> Self {
        Self {
            client,
            subject_prefix: subject_prefix.into(),
        }
    }
}

impl RegistrationMaterialClient for NatsRegistrationMaterialClient {
    type Error = ClientError;

    async fn prepare(
        &self,
        request: material_v1::PrepareRegistrationMaterialRequest,
    ) -> Result<material_v1::PrepareRegistrationMaterialResponse, Self::Error> {
        let subject = endpoint(
            &self.subject_prefix,
            "RegistrationMaterialService",
            "PrepareRegistrationMaterial",
        )?;
        let response = request_client(&self.client, subject, request.encode_to_vec()).await?;
        material_v1::PrepareRegistrationMaterialResponse::decode_from_slice(&response)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    async fn get_receipt(
        &self,
        request: material_v1::GetRegistrationMaterialReceiptRequest,
    ) -> Result<material_v1::GetRegistrationMaterialReceiptResponse, Self::Error> {
        let subject = endpoint(
            &self.subject_prefix,
            "RegistrationMaterialService",
            "GetRegistrationMaterialReceipt",
        )?;
        let response = request_client(&self.client, subject, request.encode_to_vec()).await?;
        material_v1::GetRegistrationMaterialReceiptResponse::decode_from_slice(&response)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }
}

pub trait StaticCredentialClient {
    type Error: std::error::Error + Send + Sync + 'static;

    fn provision(
        &self,
        request: material_v1::ProvisionStaticConnectionRequest,
    ) -> impl Future<Output = Result<material_v1::ProvisionStaticConnectionResponse, Self::Error>> + Send;
    fn replace(
        &self,
        request: material_v1::ReplaceStaticCredentialRequest,
    ) -> impl Future<Output = Result<material_v1::ReplaceStaticCredentialResponse, Self::Error>> + Send;
}

#[derive(Clone)]
pub struct NatsStaticCredentialClient {
    client: async_nats::Client,
    subject_prefix: String,
}

impl NatsStaticCredentialClient {
    pub fn new(client: async_nats::Client, subject_prefix: impl Into<String>) -> Self {
        Self {
            client,
            subject_prefix: subject_prefix.into(),
        }
    }
}

impl StaticCredentialClient for NatsStaticCredentialClient {
    type Error = ClientError;

    async fn provision(
        &self,
        request: material_v1::ProvisionStaticConnectionRequest,
    ) -> Result<material_v1::ProvisionStaticConnectionResponse, Self::Error> {
        let subject = endpoint(
            &self.subject_prefix,
            "StaticCredentialControlService",
            "ProvisionStaticConnection",
        )?;
        let response = request_client(&self.client, subject, request.encode_to_vec()).await?;
        material_v1::ProvisionStaticConnectionResponse::decode_from_slice(&response)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }

    async fn replace(
        &self,
        request: material_v1::ReplaceStaticCredentialRequest,
    ) -> Result<material_v1::ReplaceStaticCredentialResponse, Self::Error> {
        let subject = endpoint(
            &self.subject_prefix,
            "StaticCredentialControlService",
            "ReplaceStaticCredential",
        )?;
        let response = request_client(&self.client, subject, request.encode_to_vec()).await?;
        material_v1::ReplaceStaticCredentialResponse::decode_from_slice(&response)
            .map_err(|error| ClientError::Decode(error.to_string()))
    }
}
