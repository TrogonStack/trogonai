use sha2::{Digest as _, Sha256};
use std::time::SystemTime;

use grpc_nats_micro::ContentType;
use trogon_nats::RequestClient;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProjectResourceParent;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquireCredentialResponse, AcquisitionFailure, AcquisitionId, AcquisitionRef,
    AcquisitionStatus, GetCredentialAcquisitionRequest, GetCredentialAcquisitionResponse, acquire_credential_response,
    connector_credential_use, get_credential_acquisition_response,
};

use super::{
    AcquisitionClientError, BrokerAcquisitionConfig, ExpectedAcquisitionError, RequestDigest, VerifiedCredential,
};

#[derive(Debug)]
pub enum AcquisitionOutcome {
    Credential(VerifiedCredential),
    Status(AcquisitionStatus),
    Failure(AcquisitionFailure),
}

pub struct BrokerAcquisitionClient<N> {
    nats: N,
    config: BrokerAcquisitionConfig,
}

impl<N> BrokerAcquisitionClient<N>
where
    N: RequestClient,
{
    pub const fn new(nats: N, config: BrokerAcquisitionConfig) -> Self {
        Self { nats, config }
    }

    /// Acquire provider material for one admitted invocation.
    ///
    /// The request carries only typed references. There is no parameter for a
    /// secret, key, host, scope, or reply key.
    pub async fn acquire(
        &self,
        request: &AcquireCredentialRequest,
    ) -> Result<AcquisitionOutcome, AcquisitionClientError<N::RequestError>> {
        let expected_acquisition = self.expected_acquisition(request)?;
        let payload = ContentType::Protobuf
            .encode(request)
            .map_err(AcquisitionClientError::Encode)?;
        let request_digest = RequestDigest::of(&payload);
        let response: AcquireCredentialResponse = self.call(self.config.acquire_endpoint(), request).await?;
        match response.result {
            Some(acquire_credential_response::Result::Credential(sealed)) => {
                let credential = VerifiedCredential::open(
                    &sealed,
                    &request_digest,
                    &expected_acquisition,
                    self.config.executor_xkey(),
                    self.config.service_xkey(),
                    SystemTime::now(),
                )?;
                Ok(AcquisitionOutcome::Credential(credential))
            }
            Some(acquire_credential_response::Result::Status(status)) => Ok(AcquisitionOutcome::Status(*status)),
            Some(acquire_credential_response::Result::Failure(failure)) => Ok(AcquisitionOutcome::Failure(*failure)),
            None => Err(AcquisitionClientError::MissingResult),
        }
    }

    /// Read redacted acquisition status after a lost reply. This can never
    /// return credential material.
    pub async fn get(
        &self,
        request: &GetCredentialAcquisitionRequest,
    ) -> Result<Result<AcquisitionStatus, AcquisitionFailure>, AcquisitionClientError<N::RequestError>> {
        let requested = request
            .acquisition_ref
            .as_option()
            .ok_or(ExpectedAcquisitionError::MissingAcquisitionRef)?;
        let response: GetCredentialAcquisitionResponse = self.call(self.config.get_endpoint(), request).await?;
        match response.result {
            Some(get_credential_acquisition_response::Result::Status(status)) => {
                if status.acquisition_ref.as_option() != Some(requested) {
                    return Err(AcquisitionClientError::StatusAcquisitionMismatch);
                }
                Ok(Ok(*status))
            }
            Some(get_credential_acquisition_response::Result::Failure(failure)) => Ok(Err(*failure)),
            None => Err(AcquisitionClientError::MissingResult),
        }
    }

    async fn call<Req, Resp>(
        &self,
        endpoint: &grpc_nats_micro::EndpointBinding,
        request: &Req,
    ) -> Result<Resp, AcquisitionClientError<N::RequestError>>
    where
        Req: buffa::Message + serde::Serialize,
        Resp: buffa::Message + serde::de::DeserializeOwned,
        N::RequestError: 'static,
    {
        grpc_nats_micro::client::request(
            &self.nats,
            endpoint,
            ContentType::Protobuf,
            request,
            self.config.timeout(),
        )
        .await
        .map_err(Into::into)
    }

    fn expected_acquisition(
        &self,
        request: &AcquireCredentialRequest,
    ) -> Result<AcquisitionRef, ExpectedAcquisitionError> {
        let grant_ref = match request.r#use.as_option().and_then(|r#use| r#use.binding.as_ref()) {
            Some(connector_credential_use::Binding::HttpProxy(binding)) => binding
                .grant_ref
                .as_option()
                .ok_or(ExpectedAcquisitionError::MissingGrant)?,
            Some(connector_credential_use::Binding::McpSession(grant)) => grant
                .grant_ref
                .as_option()
                .ok_or(ExpectedAcquisitionError::MissingGrant)?,
            None => return Err(ExpectedAcquisitionError::MissingUse),
        };
        let invocation = request
            .invocation_id
            .as_option()
            .ok_or(ExpectedAcquisitionError::MissingInvocation)?;
        let project = grant_ref
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .ok_or(ExpectedAcquisitionError::MissingProject)?;
        Ok(AcquisitionRef {
            tenant_id: NodeId {
                value: self.config.route().tenant().as_str().to_owned(),
            }
            .into(),
            resource_parent: ProjectResourceParent {
                project_id: project.clone().into(),
            }
            .into(),
            acquisition_id: AcquisitionId {
                sha256: acquisition_digest(
                    self.config.route().tenant().as_str(),
                    &project.value,
                    &grant_ref.grant_id.value,
                    &invocation.value,
                )
                .to_vec(),
            }
            .into(),
        })
    }
}

fn acquisition_digest(tenant: &str, project: &str, grant: &str, invocation: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for field in [
        "trogon/credential-broker/acquisition/v1",
        tenant,
        project,
        grant,
        invocation,
    ] {
        let bytes = field.as_bytes();
        hasher.update((bytes.len() as u32).to_be_bytes());
        hasher.update(bytes);
    }
    hasher.finalize().into()
}
