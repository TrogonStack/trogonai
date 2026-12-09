use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use trogon_connector_control::consent_redirect::{AuthorizationMetadataSource, PinnedAuthorizationMetadata};
use trogon_credential_domain::RuntimeServiceId;
use trogon_key_management::TenantId;
use trogon_service_config::SecretReference;
use trogon_std::env::ReadEnv;
use trogon_std::{ReadFile, SecretString};
use trogonai_proto::connections::types::v1alpha1::{
    PlatformResourceParent, ProjectResourceParent, ProviderAppId, ProviderAppParent, ProviderAppRef,
    provider_app_parent,
};
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use zeroize::Zeroizing;

use crate::account_identity::history_authority::{
    AccountIdentityProbeWorkerRegistry, AccountIdentityProbeWorkerRegistryError, RegisteredAccountIdentityProbeWorker,
};
use crate::authorization_code_custody::{XkeySealedCodeOpener, XkeySealedVerifierOpener};
use crate::capsule::{
    CapsuleCaller, CapsuleCipher, CapsuleServiceRegistration, CapsuleServiceRegistry, RegisteredCapsuleAdmission,
    StaticCapsuleRegistry,
};
use crate::oauth_state::{
    OAuthStateEnvironment, OAuthStateKeyEntry, OAuthStateKeyMaterial, OAuthStateKeyRing, OAuthStateKeyRingAdapter,
};
use crate::{RequesterXkey, TenantAccount, XkeySealer};

use super::ConnectorAuthoritiesError;

/// Operator-pinned callback URLs and public service identities for one environment.
#[derive(Clone)]
pub struct NativeConnectorCallbacks {
    pub metadata: PinnedAuthorizationMetadata,
    pub services: StaticCapsuleRegistry,
    state_rings: Vec<StateRingFiles>,
    broker_recipient_seed_files: BTreeMap<TenantAccount, PathBuf>,
    pub(super) probe_workers: ConfiguredProbeWorkers,
}

/// Keys and admission for the native Connector's PKCE and code-exchange servers.
pub struct NativeCallbackCapsules {
    pub admission: RegisteredCapsuleAdmission<StaticCapsuleRegistry>,
    pub cipher: CapsuleCipher,
    pub code_opener: XkeySealedCodeOpener,
    pub verifier_opener: XkeySealedVerifierOpener,
    pub broker: CapsuleCaller,
    pub broker_recipient: RequesterXkey,
}

impl NativeConnectorCallbacks {
    /// Opens the configured tenant recipient and the same service identity used for replies.
    pub async fn open_capsules(
        &self,
        tenant: &TenantAccount,
        service_key_reference: &SecretReference,
        service_sealer: &XkeySealer,
        env: &impl ReadEnv,
        fs: &impl ReadFile,
    ) -> Result<NativeCallbackCapsules, ConnectorAuthoritiesError> {
        use ConnectorAuthoritiesError::{InvalidCallbackKeys, MissingCallbackKeys};

        let broker = self.services.broker(tenant).await.map_err(|_| MissingCallbackKeys)?;
        let recipient_file = self
            .broker_recipient_seed_files
            .get(tenant)
            .ok_or(MissingCallbackKeys)?;
        let recipient_seed = Zeroizing::new(
            fs.read_to_string(recipient_file)
                .map_err(ConnectorAuthoritiesError::ReadCallbackRecipientKey)?,
        );
        let recipient_seed = SecretString::new(recipient_seed.trim()).map_err(|_| InvalidCallbackKeys)?;
        let service_seed = crate::release_sources::read_seed(service_key_reference, env, fs)
            .map_err(ConnectorAuthoritiesError::ReadCallbackServiceKey)?;
        let code_opener = XkeySealedCodeOpener::from_seed(&service_seed).map_err(|_| InvalidCallbackKeys)?;
        let public_key = code_opener.public_key();
        if public_key != service_sealer.public_key() {
            return Err(InvalidCallbackKeys);
        }
        let sender = RequesterXkey::parse(&public_key).map_err(|_| InvalidCallbackKeys)?;
        let verifier_opener =
            XkeySealedVerifierOpener::from_seed(&recipient_seed, sender).map_err(|_| InvalidCallbackKeys)?;
        if !verifier_opener.matches_recipient(broker.recipient_xkey()) {
            return Err(InvalidCallbackKeys);
        }
        Ok(NativeCallbackCapsules {
            admission: RegisteredCapsuleAdmission::new(self.services.clone()),
            cipher: CapsuleCipher::from_service_seed(&service_seed).map_err(|_| InvalidCallbackKeys)?,
            code_opener,
            verifier_opener,
            broker: CapsuleCaller::from_registered_service(tenant.clone(), broker.service().clone()),
            broker_recipient: broker.recipient_xkey().clone(),
        })
    }

    /// Opens the state signer and verifier for the registered tenant and exact app callback.
    pub async fn state_ring(
        &self,
        tenant: &TenantAccount,
        app: &ProviderAppRef,
        fs: &impl ReadFile,
    ) -> Result<OAuthStateKeyRingAdapter, ConnectorAuthoritiesError> {
        use ConnectorAuthoritiesError::MissingOAuthStateRing;
        self.services
            .connections_service(tenant)
            .await
            .map_err(|_| MissingOAuthStateRing)?;
        let metadata = self
            .metadata
            .authorization_metadata(app)
            .await
            .map_err(|_| MissingOAuthStateRing)?;
        let authority = metadata.callback_authority().map_err(|_| MissingOAuthStateRing)?;
        let ring = self
            .state_rings
            .iter()
            .find(|ring| ring.tenant == *tenant && ring.callback_host == authority)
            .ok_or(MissingOAuthStateRing)?;
        let tenant = TenantId::new(tenant.as_str()).map_err(|_| ConnectorAuthoritiesError::InvalidOAuthCallbacks)?;
        let scope = OAuthStateEnvironment::new(tenant, metadata.environment, authority)?;
        let entries = ring
            .keys
            .iter()
            .map(|key| key.load(&scope, fs))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(OAuthStateKeyRingAdapter::new(OAuthStateKeyRing::with_clock(
            scope,
            ring.current_version,
            entries,
            || {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
                    .unwrap_or(i64::MAX)
            },
        )?))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CallbackConfigWire {
    environment: String,
    apps: Vec<AppCallbackWire>,
    services: Vec<CallbackServicesWire>,
    #[serde(default)]
    state_rings: Vec<StateRingWire>,
    #[serde(default)]
    identity_probe_workers: Vec<IdentityProbeWorkerWire>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityProbeWorkerWire {
    tenant: String,
    service: String,
    sender_xkey: String,
}

#[derive(Clone)]
pub(super) struct ConfiguredProbeWorkers(Arc<BTreeMap<TenantAccount, RegisteredAccountIdentityProbeWorker>>);

impl AccountIdentityProbeWorkerRegistry for ConfiguredProbeWorkers {
    async fn probe_worker(
        &self,
        tenant: &TenantAccount,
    ) -> Result<RegisteredAccountIdentityProbeWorker, AccountIdentityProbeWorkerRegistryError> {
        self.0
            .get(tenant)
            .cloned()
            .ok_or(AccountIdentityProbeWorkerRegistryError::NotFound)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StateRingWire {
    tenant: String,
    callback_host: String,
    current_version: u32,
    keys: Vec<StateKeyFile>,
}

#[derive(Clone)]
struct StateRingFiles {
    tenant: TenantAccount,
    callback_host: String,
    current_version: u32,
    keys: Vec<StateKeyFile>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct StateKeyFile {
    version: u32,
    activated_at: i64,
    retired_at: Option<i64>,
    revoked_at: Option<i64>,
    material_file: PathBuf,
}

impl StateKeyFile {
    fn load(
        &self,
        environment: &OAuthStateEnvironment,
        fs: &impl ReadFile,
    ) -> Result<OAuthStateKeyEntry, ConnectorAuthoritiesError> {
        let encoded = Zeroizing::new(
            fs.read_to_string(&self.material_file)
                .map_err(ConnectorAuthoritiesError::ReadOAuthStateKey)?,
        );
        let mut bytes = Zeroizing::new([0; 32]);
        let length = URL_SAFE_NO_PAD
            .decode_slice(encoded.trim(), bytes.as_mut())
            .map_err(|_| ConnectorAuthoritiesError::InvalidOAuthStateKey)?;
        if length != bytes.len() {
            return Err(ConnectorAuthoritiesError::InvalidOAuthStateKey);
        }
        let material = OAuthStateKeyMaterial::new(bytes);
        let tenant = environment.tenant.clone();
        let purpose = environment.purpose.clone();
        Ok(match (self.retired_at, self.revoked_at) {
            (None, None) => OAuthStateKeyEntry::active(self.version, tenant, purpose, self.activated_at, material)?,
            (Some(at), None) => {
                OAuthStateKeyEntry::retired(self.version, tenant, purpose, self.activated_at, at, material)?
            }
            (None, Some(at)) => {
                OAuthStateKeyEntry::revoked(self.version, tenant, purpose, self.activated_at, at, material)?
            }
            (Some(_), Some(_)) => return Err(ConnectorAuthoritiesError::InvalidOAuthStateKey),
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
enum AppCallbackWire {
    Platform {
        app_id: String,
        callback_uri: String,
    },
    Project {
        project_id: String,
        app_id: String,
        callback_uri: String,
    },
}

impl AppCallbackWire {
    fn into_pin(self) -> Result<(ProviderAppRef, String), ConnectorAuthoritiesError> {
        let (scope, app_id, callback_uri) = match self {
            Self::Platform { app_id, callback_uri } => (
                provider_app_parent::Scope::Platform(PlatformResourceParent {}.into()),
                app_id,
                callback_uri,
            ),
            Self::Project {
                project_id,
                app_id,
                callback_uri,
            } => {
                if project_id.trim().is_empty() {
                    return Err(ConnectorAuthoritiesError::InvalidOAuthCallbacks);
                }
                let parent = ProjectResourceParent {
                    project_id: ProjectId { value: project_id }.into(),
                };
                (provider_app_parent::Scope::Project(parent.into()), app_id, callback_uri)
            }
        };
        let reference = ProviderAppRef {
            resource_parent: ProviderAppParent { scope: Some(scope) }.into(),
            provider_app_id: ProviderAppId { value: app_id }.into(),
        };
        Ok((reference, callback_uri))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallbackServicesWire {
    tenant: String,
    connections_service: String,
    callback_sender_xkey: String,
    broker_service: String,
    broker_recipient_xkey: String,
    broker_recipient_seed_file: Option<PathBuf>,
}

impl CallbackServicesWire {
    fn into_registration(self) -> Result<CapsuleServiceRegistration, ConnectorAuthoritiesError> {
        use ConnectorAuthoritiesError::InvalidOAuthCallbacks;
        let tenant = TenantAccount::parse(&self.tenant).map_err(|_| InvalidOAuthCallbacks)?;
        let connections = RuntimeServiceId::new(self.connections_service).map_err(|_| InvalidOAuthCallbacks)?;
        let broker = RuntimeServiceId::new(self.broker_service).map_err(|_| InvalidOAuthCallbacks)?;
        let callback = RequesterXkey::parse(&self.callback_sender_xkey).map_err(|_| InvalidOAuthCallbacks)?;
        let broker_recipient = RequesterXkey::parse(&self.broker_recipient_xkey).map_err(|_| InvalidOAuthCallbacks)?;
        Ok(
            CapsuleServiceRegistration::new(tenant, connections, broker, broker_recipient)
                .with_callback_sender_xkey(callback),
        )
    }
}

impl CallbackConfigWire {
    pub(super) fn into_callbacks(self) -> Result<NativeConnectorCallbacks, ConnectorAuthoritiesError> {
        use ConnectorAuthoritiesError::InvalidOAuthCallbacks;
        if self.apps.is_empty() || self.services.is_empty() {
            return Err(InvalidOAuthCallbacks);
        }
        let apps = self
            .apps
            .into_iter()
            .map(AppCallbackWire::into_pin)
            .collect::<Result<Vec<_>, _>>()?;
        let mut services = Vec::with_capacity(self.services.len());
        let mut broker_recipient_seed_files = BTreeMap::new();
        for mut wire in self.services {
            let seed_file = wire.broker_recipient_seed_file.take();
            let service = wire.into_registration()?;
            if let Some(file) = seed_file {
                broker_recipient_seed_files.insert(service.tenant().clone(), file);
            }
            services.push(service);
        }
        let mut state_rings: Vec<StateRingFiles> = Vec::new();
        for wire in self.state_rings {
            let tenant = TenantAccount::parse(&wire.tenant).map_err(|_| InvalidOAuthCallbacks)?;
            if !services.iter().any(|service| service.tenant() == &tenant)
                || state_rings
                    .iter()
                    .any(|ring| ring.tenant == tenant && ring.callback_host == wire.callback_host)
            {
                return Err(InvalidOAuthCallbacks);
            }
            state_rings.push(StateRingFiles {
                tenant,
                callback_host: wire.callback_host,
                current_version: wire.current_version,
                keys: wire.keys,
            });
        }
        let mut probe_workers = BTreeMap::new();
        for wire in self.identity_probe_workers {
            use ConnectorAuthoritiesError::InvalidIdentityProbeWorker;
            let tenant = TenantAccount::parse(&wire.tenant).map_err(|_| InvalidIdentityProbeWorker)?;
            let worker = RuntimeServiceId::new(wire.service).map_err(|_| InvalidIdentityProbeWorker)?;
            let sender = RequesterXkey::parse(&wire.sender_xkey).map_err(|_| InvalidIdentityProbeWorker)?;
            let tenant_services = services
                .iter()
                .find(|service| service.tenant() == &tenant)
                .ok_or(InvalidIdentityProbeWorker)?;
            if &worker == tenant_services.connections_service()
                || &worker == tenant_services.broker_service()
                || &sender == tenant_services.broker_recipient_xkey()
                || probe_workers
                    .insert(tenant, RegisteredAccountIdentityProbeWorker::new(worker, sender))
                    .is_some()
            {
                return Err(InvalidIdentityProbeWorker);
            }
        }
        Ok(NativeConnectorCallbacks {
            metadata: PinnedAuthorizationMetadata::new(self.environment, apps).map_err(|_| InvalidOAuthCallbacks)?,
            services: StaticCapsuleRegistry::new(services).map_err(|_| InvalidOAuthCallbacks)?,
            state_rings,
            broker_recipient_seed_files,
            probe_workers: ConfiguredProbeWorkers(Arc::new(probe_workers)),
        })
    }
}
