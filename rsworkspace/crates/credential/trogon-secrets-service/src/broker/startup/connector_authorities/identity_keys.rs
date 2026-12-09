use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use trogon_std::ReadFile;
use zeroize::Zeroizing;

use crate::TenantAccount;
use crate::account_identity::{
    AccountIdentityKey, AccountIdentityKeys, AdmittedKeyRing, FingerprintInput, KeyError, RegistryScope,
    StaticAccountIdentityKeys, StaticKeyRing,
};
use crate::broker::store::RestoreFence;

use super::ConnectorAuthoritiesError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IdentityKeyRingWire {
    tenant: String,
    project: String,
    epoch: u64,
    write_generation: u32,
    recovery_fence: u64,
    keys: Vec<IdentityKeyFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityKeyFile {
    generation: u32,
    material_file: PathBuf,
}

#[derive(Clone)]
pub(super) struct IdentityKeyRingFiles {
    admitted: AdmittedKeyRing,
    files: BTreeMap<u32, PathBuf>,
}

impl IdentityKeyRingFiles {
    pub(super) fn from_wire(wire: IdentityKeyRingWire) -> Result<(RegistryScope, Self), ConnectorAuthoritiesError> {
        use ConnectorAuthoritiesError::InvalidAccountIdentityKeys;
        let tenant = TenantAccount::parse(&wire.tenant).map_err(|_| InvalidAccountIdentityKeys)?;
        let scope = RegistryScope::new(tenant, wire.project).map_err(|_| InvalidAccountIdentityKeys)?;
        let mut files = BTreeMap::new();
        for key in wire.keys {
            if key.material_file.as_os_str().is_empty() || files.insert(key.generation, key.material_file).is_some() {
                return Err(InvalidAccountIdentityKeys);
            }
        }
        let generations: BTreeSet<_> = files.keys().copied().collect();
        let admitted = AdmittedKeyRing::new(wire.epoch, wire.write_generation, generations, wire.recovery_fence)
            .map_err(|_| InvalidAccountIdentityKeys)?;
        Ok((scope, Self { admitted, files }))
    }

    pub(super) async fn open(
        &self,
        scope: RegistryScope,
        fence: RestoreFence,
        fs: &(dyn ReadFile + Sync),
    ) -> Result<impl AccountIdentityKeys + use<>, ConnectorAuthoritiesError> {
        let current = fence
            .current()
            .await
            .map_err(ConnectorAuthoritiesError::AccountIdentityRestoreFence)?;
        if current != self.admitted.recovery_fence {
            return Err(ConnectorAuthoritiesError::StaleAccountIdentityKeys);
        }
        let mut keys = BTreeMap::new();
        for (&generation, path) in &self.files {
            let encoded = Zeroizing::new(
                fs.read_to_string(path)
                    .map_err(ConnectorAuthoritiesError::ReadAccountIdentityKey)?,
            );
            let mut material = Zeroizing::new([0; 32]);
            let size = URL_SAFE_NO_PAD
                .decode_slice(encoded.trim(), material.as_mut())
                .map_err(|_| ConnectorAuthoritiesError::InvalidAccountIdentityKeys)?;
            if size != material.len() {
                return Err(ConnectorAuthoritiesError::InvalidAccountIdentityKeys);
            }
            keys.insert(generation, AccountIdentityKey::from_material(material));
        }
        let ring = StaticKeyRing::new(self.admitted.clone(), keys)
            .map_err(|_| ConnectorAuthoritiesError::InvalidAccountIdentityKeys)?;
        let keys = StaticAccountIdentityKeys::new([(scope.clone(), ring)])
            .map_err(|_| ConnectorAuthoritiesError::InvalidAccountIdentityKeys)?;
        let authority = RestoreFencedIdentityKeys { keys, fence };
        authority
            .admitted(&scope)
            .await
            .map_err(|_| ConnectorAuthoritiesError::StaleAccountIdentityKeys)?;
        Ok(authority)
    }
}

struct RestoreFencedIdentityKeys {
    keys: StaticAccountIdentityKeys,
    fence: RestoreFence,
}

impl AccountIdentityKeys for RestoreFencedIdentityKeys {
    async fn admitted(&self, scope: &RegistryScope) -> Result<AdmittedKeyRing, KeyError> {
        let ring = self.keys.admitted(scope).await?;
        let epoch = self.fence.current().await.map_err(|_| KeyError::Unavailable)?;
        if epoch != ring.recovery_fence {
            return Err(KeyError::Unavailable);
        }
        Ok(ring)
    }

    async fn alias(
        &self,
        scope: &RegistryScope,
        generation: u32,
        input: &FingerprintInput,
    ) -> Result<[u8; 32], KeyError> {
        self.admitted(scope).await?;
        self.keys.alias(scope, generation, input).await
    }
}
