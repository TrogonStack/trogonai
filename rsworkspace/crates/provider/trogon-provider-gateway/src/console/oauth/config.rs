use std::path::{Path, PathBuf};

use serde::Deserialize;
use tokio::io::AsyncReadExt;
use trogon_connector_control::authorization_attempts::{
    callback_gateway::{BrowserBindingKey, StaticXkeyRegistration},
    callback_transport::{
        CallbackHandoffRoute, CallbackReceiverKeyPin, GatewayCallbackXkey, TrustedCallbackEdge, connect_callback_edge,
    },
};
use trogon_nats::NatsConfig;
use trogon_secrets_client::TenantAccount;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use url::Url;
use zeroize::Zeroizing;

use super::{
    ConsoleError, Personal,
    control::Control,
    profiles::{Profile, Profiles},
};
use crate::{constants::NATS_TIMEOUT, settings_rpc::load_policy};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AdditionalProvider {
    provider: String,
    accounts: Vec<Profile>,
    connector_id: String,
    release_id: String,
    definition_digest: String,
    authorization_endpoint: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    provider: Option<String>,
    #[serde(default)]
    additional_providers: Vec<AdditionalProvider>,
    #[serde(default)]
    gateway_routes: Vec<super::gateway::RouteConfig>,
    label: String,
    #[serde(default)]
    additional_accounts: Vec<Profile>,
    project: String,
    connector_id: String,
    release_id: String,
    definition_digest: String,
    authorization_endpoint: String,
    callback_service: String,
    sender_public_key: String,
    receiver_public_key: String,
    sender_seed_file: PathBuf,
    browser_binding_key_file: PathBuf,
}

fn release_pin(
    connector_id: String,
    release_id: String,
    digest_hex: String,
) -> Result<types::ConnectorReleaseRef, ConsoleError> {
    let mut digest = [0; 32];
    hex::decode_to_slice(digest_hex, &mut digest).map_err(|_| ConsoleError::Configuration)?;
    let release = types::ConnectorReleaseRef {
        release_id: types::ConnectorReleaseId { value: release_id }.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".into(),
            value: digest.to_vec(),
        }
        .into(),
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId { value: connector_id }.into(),
        }
        .into(),
    };
    Ok(release)
}

impl AdditionalProvider {
    pub(super) fn install(self, control: &mut Control, profiles: &mut Profiles) -> Result<(), ConsoleError> {
        let release = release_pin(self.connector_id, self.release_id, self.definition_digest)?;
        let endpoint = Url::parse(&self.authorization_endpoint).map_err(|_| ConsoleError::Configuration)?;
        control
            .add_provider(profiles, self.provider, self.accounts, release, endpoint)
            .map_err(|_| ConsoleError::Configuration)
    }
}

async fn read_key(path: &Path) -> Result<Zeroizing<Vec<u8>>, ConsoleError> {
    let mut buf = Zeroizing::new(Vec::with_capacity(257));
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| ConsoleError::Configuration)?;
    file.take(257)
        .read_to_end(&mut buf)
        .await
        .map_err(|_| ConsoleError::Configuration)?;
    if buf.is_empty() || buf.len() > 256 {
        return Err(ConsoleError::Configuration);
    }
    Ok(buf)
}

impl Personal {
    pub(in crate::console) async fn load(
        path: &Path,
        origin: &str,
        tenant: &TenantAccount,
        nats: &NatsConfig,
    ) -> Result<Self, ConsoleError> {
        let config: Config = load_policy(path).await.map_err(|_| ConsoleError::Configuration)?;
        let mut profiles = Profiles::new(config.label, config.additional_accounts)?;
        let endpoint = Url::parse(&config.authorization_endpoint).map_err(|_| ConsoleError::Configuration)?;
        if config.project.is_empty()
            || config.project.len() > 256
            || config.project.trim() != config.project
            || config.project.chars().any(char::is_control)
        {
            return Err(ConsoleError::Configuration);
        }
        let release = release_pin(config.connector_id, config.release_id, config.definition_digest)?;
        let mut control = Control::new(
            tenant.clone(),
            nats.clone(),
            config.project.clone(),
            release,
            endpoint,
            format!("{origin}/auth/provider/callback"),
        )
        .map_err(|_| ConsoleError::Configuration)?;
        if let Some(name) = config.provider {
            control
                .name_primary(&mut profiles, name)
                .map_err(|_| ConsoleError::Configuration)?;
        }
        for provider in config.additional_providers {
            provider.install(&mut control, &mut profiles)?;
        }
        let gateways = super::gateway::Routes::load(config.gateway_routes, &profiles).await?;
        let route = CallbackHandoffRoute::new(tenant.to_string(), config.callback_service)
            .map_err(|_| ConsoleError::Configuration)?;
        let sender = {
            let seed = read_key(&config.sender_seed_file).await?;
            GatewayCallbackXkey::from_seed(
                std::str::from_utf8(&seed)
                    .map_err(|_| ConsoleError::Configuration)?
                    .trim_end(),
            )
            .map_err(|_| ConsoleError::Configuration)?
        };
        if sender.public_key() != config.sender_public_key || config.receiver_public_key == config.sender_public_key {
            return Err(ConsoleError::Configuration);
        }
        let registration = StaticXkeyRegistration::new([config.sender_public_key]);
        let receiver = CallbackReceiverKeyPin::from_public_key(&config.receiver_public_key)
            .map_err(|_| ConsoleError::Configuration)?;
        let key = BrowserBindingKey::from_bytes(
            read_key(&config.browser_binding_key_file)
                .await?
                .as_slice()
                .try_into()
                .map_err(|_| ConsoleError::Configuration)?,
        );
        let client = connect_callback_edge(nats, NATS_TIMEOUT, &route)
            .await
            .map_err(|_| ConsoleError::Connection)?;
        Ok(Self {
            enrollment: None,
            tenant: tenant.to_string(),
            gateways,
            profiles,
            project: config.project,
            control,
            key,
            redirect: format!("{origin}/auth/provider/callback"),
            edge: TrustedCallbackEdge::new(client, route, sender, receiver, registration),
        })
    }
}
