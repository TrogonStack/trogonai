//! A browser can select only a configured profile and the revision it saw.
//! Tenant, owner, project, release and authorization endpoint are server-side.
mod constants;
mod links;
mod validation;

use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream;
use buffa::Message;
use buffa_types::google::protobuf::Timestamp;
use grpc_nats_micro::{ContentType, ReplyError, status_codec::decode_reply};
use serde::de::DeserializeOwned;
use trogon_connector_control::authorization_attempts::{ConsentAction, ConsentContext, ConsentMutationKey};
use trogon_connector_control::consent_control::{
    ConsentTrustError,
    browser::{BROWSER_PROOFS_BUCKET, BrowserMutation, BrowserRegistry},
};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};
use trogon_secrets_client::TenantAccount;
use trogonai_base_proto::google::rpc::Code;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionResourceName;
use trogonai_connections_proto::authorization_attempts::v1alpha1::BrowserBindingDigest;
use trogonai_connections_proto::control::v1alpha1::{self as rpc, ControlAction};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use url::Url;
use uuid::Uuid;

use super::profiles::{Profile, Profiles};
use crate::constants::{MAX_CONTROL_RECORD_BYTES, NATS_TIMEOUT};
use links::Links;
use validation::{check_receipt, terminal};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Error {
    Denied,
    Unavailable,
    Invalid,
    Conflict,
}

impl From<ConsentTrustError> for Error {
    fn from(error: ConsentTrustError) -> Self {
        match error {
            ConsentTrustError::Denied => Self::Denied,
            ConsentTrustError::Unavailable(_) => Self::Unavailable,
        }
    }
}

pub(super) struct Started {
    pub(super) connection_id: String,
    pub(super) authorization_url: Url,
}

pub(super) struct Control {
    tenant: TenantAccount,
    nats: NatsConfig,
    parent: types::ProjectResourceParent,
    providers: Vec<Provider>,
    callback: String,
}

struct Provider {
    name: Option<String>,
    release: types::ConnectorReleaseRef,
    endpoint: Url,
}

struct Caller<'a> {
    provider: &'a Provider,
    client: async_nats::Client,
    context: ConsentContext,
    subject: String,
    links: Links,
}

fn now() -> Result<i64, Error> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|t| t.as_secs().try_into().ok())
        .ok_or(Error::Unavailable)
}

fn mutation(expected_revision: Option<u64>) -> Result<rpc::ControlMutation, Error> {
    Ok(rpc::ControlMutation {
        request_id: rpc::ControlRequestId {
            value: Uuid::new_v4().to_string(),
        }
        .into(),
        issued_at: Timestamp {
            seconds: now()?,
            ..Default::default()
        }
        .into(),
        expected_revision,
    })
}

impl Control {
    pub(super) fn new(
        tenant: TenantAccount,
        nats: NatsConfig,
        project: String,
        release: types::ConnectorReleaseRef,
        authorization_endpoint: Url,
        callback: String,
    ) -> Result<Self, Error> {
        validation::settings(&project, &release, &authorization_endpoint)?;
        Ok(Self {
            tenant,
            nats,
            parent: types::ProjectResourceParent {
                project_id: ProjectId { value: project }.into(),
            },
            providers: vec![Provider {
                name: None,
                release,
                endpoint: authorization_endpoint,
            }],
            callback,
        })
    }

    pub(super) fn name_primary(&mut self, profiles: &mut Profiles, name: String) -> Result<(), Error> {
        let [primary] = self.providers.as_mut_slice() else {
            return Err(Error::Invalid);
        };
        profiles.name_primary(&name).map_err(|_| Error::Invalid)?;
        primary.name = Some(name);
        Ok(())
    }

    pub(super) fn add_provider(
        &mut self,
        profiles: &mut Profiles,
        name: String,
        accounts: Vec<Profile>,
        release: types::ConnectorReleaseRef,
        endpoint: Url,
    ) -> Result<(), Error> {
        validation::settings(&self.parent.project_id.value, &release, &endpoint)?;
        if self
            .providers
            .iter()
            .any(|p| p.release.resource_parent == release.resource_parent)
        {
            return Err(Error::Invalid);
        }
        profiles.add_provider(&name, accounts).map_err(|_| Error::Invalid)?;
        self.providers.push(Provider {
            name: Some(name),
            release,
            endpoint,
        });
        Ok(())
    }

    pub(super) fn multiple_providers(&self) -> bool {
        self.providers.len() > 1
    }

    pub(super) fn authorization_origin(&self, profile: &Profile) -> Result<String, Error> {
        Ok(self.provider(profile)?.endpoint.origin().ascii_serialization())
    }

    fn provider(&self, profile: &Profile) -> Result<&Provider, Error> {
        self.providers
            .iter()
            .find(|p| p.name.as_deref() == profile.provider())
            .ok_or(Error::Invalid)
    }

    async fn connect(&self, person: &SubjectPrincipal) -> Result<(async_nats::Client, ConsentContext), Error> {
        if person.kind() != PrincipalKind::Person {
            return Err(Error::Denied);
        }
        let tenant = self.tenant.to_string();
        let inbox = DottedNatsToken::new(format!("_INBOX.{tenant}.{person}")).map_err(|_| Error::Invalid)?;
        let client = connect_once_with_inbox_prefix(&self.nats, self.nats.auth.clone(), NATS_TIMEOUT, &inbox)
            .await
            .map_err(|_| Error::Unavailable)?;
        let context = ConsentContext {
            tenant: tenant.clone(),
            principal: person.principal_id().as_str().to_owned(),
        };
        Ok((client, context))
    }

    pub(super) async fn returned_profile<'a>(
        &self,
        person: &SubjectPrincipal,
        profiles: &'a Profiles,
        connection_id: &str,
    ) -> Result<&'a Profile, Error> {
        let (client, context) = self.connect(person).await?;
        let store = Links::store(&client).await?;
        let mut selected = None;
        for profile in profiles.iter() {
            let link = Links::open(
                store.clone(),
                &context,
                &self.parent,
                &self.provider(profile)?.release,
                profile,
            )
            .await?;
            if link
                .resource
                .is_some_and(|name| name.connection_id.value == connection_id)
                && selected.replace(profile).is_some()
            {
                return Err(Error::Conflict);
            }
        }
        selected.ok_or(Error::Denied)
    }

    async fn caller(&self, person: &SubjectPrincipal, profile: &Profile) -> Result<Caller<'_>, Error> {
        let (client, context) = self.connect(person).await?;
        let provider = self.provider(profile)?;
        let links = Links::open(
            Links::store(&client).await?,
            &context,
            &self.parent,
            &provider.release,
            profile,
        )
        .await?;
        let tenant = &self.tenant;
        Ok(Caller {
            provider,
            client,
            context,
            subject: format!("{tenant}.connections.v1.{person}.ConnectionControlService"),
            links,
        })
    }

    pub(super) async fn current(
        &self,
        person: &SubjectPrincipal,
        profile: &Profile,
    ) -> Result<Option<rpc::ConnectionStatus>, Error> {
        let caller = self.caller(person, profile).await?;
        caller.status().await
    }

    pub(super) async fn begin(
        &self,
        person: &SubjectPrincipal,
        profile: &Profile,
        existing: Option<(&str, u64)>,
        browser_digest: BrowserBindingDigest,
    ) -> Result<Started, Error> {
        let caller = self.caller(person, profile).await?;
        if let Some((id, revision)) = existing {
            let status = caller.observed(id, revision).await?;
            let generation = status
                .authorization_generation
                .filter(|generation| *generation > 0)
                .ok_or(Error::Conflict)?;
            if terminal(&status) {
                return Err(Error::Conflict);
            }
            let request = rpc::ReconnectRequest {
                resource: status.resource,
                mutation: mutation(Some(revision))?.into(),
                expected_authorization_generation: generation,
                additional_scopes: Vec::new(),
            };
            let key = caller
                .register(BrowserMutation::Reconnect(&request), &browser_digest)
                .await?;
            let reply: rpc::ReconnectResponse = caller.send("Reconnect", &request).await?;
            return validation::started(
                self,
                caller.provider,
                reply.consent.as_option(),
                &key,
                &types::ConnectionId { value: id.to_owned() },
            );
        }
        if caller.status().await?.is_some_and(|status| !terminal(&status)) {
            return Err(Error::Conflict);
        }
        let request = rpc::StartConnectRequest {
            parent: self.parent.clone().into(),
            mutation: mutation(None)?.into(),
            owner: types::ConnectionOwner {
                owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
                    principal_id: types::PrincipalId {
                        value: caller.context.principal.clone(),
                    }
                    .into(),
                }))),
            }
            .into(),
            target: rpc::ConnectTarget {
                connector_release: caller.provider.release.clone().into(),
                method: Some(rpc::connect_target::Method::Oauth(Box::default())),
            }
            .into(),
        };
        let key = caller
            .register(BrowserMutation::Connect(&request), &browser_digest)
            .await?;
        let reply: rpc::StartConnectResponse = caller.send("StartConnect", &request).await?;
        let started = validation::started(
            self,
            caller.provider,
            reply.consent.as_option(),
            &key,
            &key.new_connection_id().ok_or(Error::Invalid)?,
        )?;
        caller.links.pin(&key.request_id).await?;
        Ok(started)
    }

    pub(super) async fn disconnect(
        &self,
        person: &SubjectPrincipal,
        profile: &Profile,
        id: &str,
        revision: u64,
    ) -> Result<(), Error> {
        let caller = self.caller(person, profile).await?;
        let status = caller.observed(id, revision).await?;
        if terminal(&status) {
            return Err(Error::Conflict);
        }
        let request = rpc::DisconnectRequest {
            resource: status.resource,
            mutation: mutation(Some(revision))?.into(),
        };
        let reply: rpc::DisconnectResponse = caller.send("Disconnect", &request).await?;
        let resource = request.resource.as_option().ok_or(Error::Invalid)?;
        let request_id = request
            .mutation
            .as_option()
            .and_then(|m| m.request_id.as_option())
            .ok_or(Error::Invalid)?;
        let receipt = reply.receipt.as_option().ok_or(Error::Invalid)?;
        check_receipt(receipt, ControlAction::Disconnect, &request_id.value, resource)?;
        let after = reply.status.as_option().ok_or(Error::Invalid)?;
        validation::status(after, resource, &caller.provider.release)?;
        if receipt.authorization_attempt.is_set() || after.stream_revision <= revision || !terminal(after) {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

impl Caller<'_> {
    async fn send<R: Message + DeserializeOwned>(
        &self,
        method: &'static str,
        request: &impl Message,
    ) -> Result<R, Error> {
        let subject = format!("{}.{method}", self.subject);
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(
            grpc_nats_micro::constants::HEADER_CONTENT_TYPE,
            ContentType::Protobuf.header_value(),
        );
        let request = async_nats::Request::new()
            .headers(headers)
            .payload(request.encode_to_vec().into())
            .timeout(Some(NATS_TIMEOUT));
        let reply = self
            .client
            .send_request(subject, request)
            .await
            .map_err(|_| Error::Unavailable)?;
        if reply.payload.len() > MAX_CONTROL_RECORD_BYTES as usize {
            return Err(Error::Invalid);
        }
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).map_err(|error| {
            let ReplyError::Service(status) = error else {
                return Error::Unavailable;
            };
            match status.code().code() {
                Code::PERMISSION_DENIED | Code::UNAUTHENTICATED => Error::Denied,
                Code::ALREADY_EXISTS | Code::FAILED_PRECONDITION | Code::ABORTED => Error::Conflict,
                Code::INVALID_ARGUMENT => Error::Invalid,
                _ => Error::Unavailable,
            }
        })
    }

    async fn register(
        &self,
        request: BrowserMutation<'_>,
        digest: &BrowserBindingDigest,
    ) -> Result<ConsentMutationKey, Error> {
        let bucket = jetstream::new(self.client.clone())
            .get_key_value(BROWSER_PROOFS_BUCKET)
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok(BrowserRegistry::new(bucket)?
            .register(&self.context, request, digest)
            .await?)
    }

    async fn status(&self) -> Result<Option<rpc::ConnectionStatus>, Error> {
        let Some(resource) = self.links.resource.as_ref() else {
            return Ok(None);
        };
        let request = rpc::GetConnectionStatusRequest {
            resource: resource.clone().into(),
        };
        let reply: rpc::GetConnectionStatusResponse = self.send("GetConnectionStatus", &request).await?;
        let status = reply.status.into_option().ok_or(Error::Invalid)?;
        validation::status(&status, resource, &self.provider.release)?;
        Ok(Some(status))
    }

    async fn observed(&self, id: &str, revision: u64) -> Result<rpc::ConnectionStatus, Error> {
        if self
            .links
            .resource
            .as_ref()
            .and_then(|name| name.connection_id.as_option())
            .is_none_or(|pin| pin.value != id)
        {
            return Err(Error::Denied);
        }
        let status = self.status().await?.ok_or(Error::Denied)?;
        if status.stream_revision != revision {
            return Err(Error::Conflict);
        }
        Ok(status)
    }
}

#[cfg(test)]
pub(super) mod tests;
