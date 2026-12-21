//! Operator access to the Virtax control API. This client has no sandbox transport.
mod codec;
mod schema;

use std::time::Duration;

use anyhow::{Result, ensure};
use prost_reflect::{DynamicMessage, MethodDescriptor};
use tokio_stream::Stream;
use tonic::body::Body;
use tonic::client::{Grpc, GrpcService};
use tonic::metadata::AsciiMetadataValue;
use tonic::{Request, Streaming};
use virtax_client::{OutsideApi, Proof, Services, reach_outside};

use crate::codec::Messages;
pub use crate::schema::{describe, method, methods, name, parse};
pub use virtax_client::api;

/// Keep operator credentials out of the worker, broker, and tenant protocol.
pub struct Control {
    transport: Transport,
    authorization: Option<AsciiMetadataValue>,
}

enum Transport {
    Ingress(Box<Services>),
    Local(tonic::transport::Channel),
}

impl Control {
    /// The typed SDK clients use the same authenticated ingress as dynamic calls.
    pub fn services(&self) -> Option<&Services> {
        match &self.transport {
            Transport::Ingress(services) => Some(services),
            Transport::Local(_) => None,
        }
    }

    /// Connect to the HTTPS ingress or a local control node on 127.0.0.1. Anonymous calls are available for sign-in.
    pub async fn connect(origin: &str, key: Option<&str>) -> Result<Self> {
        let proof = key.map(str::parse::<Proof>).transpose()?;
        let authorization = key
            .map(|key| {
                let mut value = AsciiMetadataValue::try_from(format!("Bearer {key}"))?;
                value.set_sensitive(true);
                Ok::<_, anyhow::Error>(value)
            })
            .transpose()?;
        let transport = if origin == "127.0.0.1" {
            // Pin plaintext development calls to loopback, including when a node advertises a remote leader.
            let channel = tonic::transport::Endpoint::from_static("http://127.0.0.1:7400")
                .connect()
                .await?;
            Transport::Local(channel)
        } else {
            let api: OutsideApi = origin
                .parse()
                .map_err(|_| anyhow::anyhow!("expected an HTTPS DNS origin or 127.0.0.1"))?;
            Transport::Ingress(Box::new(reach_outside(&api, proof).await?))
        };
        Ok(Self {
            transport,
            authorization,
        })
    }

    /// The same transport serves unary calls and streams. Unary request producers must send one message.
    pub async fn call(
        &self,
        method: &MethodDescriptor,
        messages: impl Stream<Item = DynamicMessage> + Send + 'static,
        deadline: Duration,
    ) -> Result<Streaming<DynamicMessage>> {
        let authorization = self.authorization.as_ref();
        match &self.transport {
            Transport::Ingress(services) => invoke(services.route(), method, messages, authorization, deadline).await,
            Transport::Local(channel) => invoke(channel.clone(), method, messages, authorization, deadline).await,
        }
    }
}

async fn invoke(
    route: impl GrpcService<Body, ResponseBody = Body>,
    rpc: &MethodDescriptor,
    messages: impl Stream<Item = DynamicMessage> + Send + 'static,
    authorization: Option<&AsciiMetadataValue>,
    deadline: Duration,
) -> Result<Streaming<DynamicMessage>> {
    ensure!(method(&name(rpc))? == *rpc, "unknown control method");
    let path = format!("/{}/{}", rpc.parent_service().full_name(), rpc.name()).parse()?;
    let mut request = Request::new(messages);
    request.set_timeout(deadline);
    if let Some(value) = authorization {
        request.metadata_mut().insert(api::proof::METADATA, value.clone());
    }
    let mut client = Grpc::new(route);
    client
        .ready()
        .await
        .map_err(|_| anyhow::anyhow!("Virtax transport unavailable"))?;
    let response = client
        .streaming(request, path, Messages(rpc.clone()))
        .await
        .map_err(|status| anyhow::anyhow!("{} failed ({})", name(rpc), status.code()))?;
    Ok(response.into_inner())
}

#[cfg(test)]
mod tests;
