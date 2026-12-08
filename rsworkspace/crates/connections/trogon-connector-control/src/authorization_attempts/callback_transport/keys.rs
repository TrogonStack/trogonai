use std::collections::BTreeMap;
use std::fmt;

use nkeys::XKey;
use trogon_nats::NatsToken;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallbackKeyError {
    #[error("gateway callback xkey seed is invalid")]
    GatewaySeed,
    #[error("connections callback receiver xkey seed is invalid")]
    ReceiverSeed,
    #[error("gateway callback xkey public key is invalid")]
    GatewayPublicKey,
    #[error("connections callback receiver public key is invalid")]
    ReceiverPublicKey,
    #[error("callback handoff xkey sealing failed")]
    Seal,
    #[error("callback handoff xkey opening failed")]
    Open,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallbackRegistrationError {
    #[error("callback tenant account is not a valid NATS subject token: {0}")]
    Tenant(String),
    #[error("callback gateway service id is not a valid NATS subject token: {0}")]
    GatewayService(String),
    #[error("a callback caller is already registered for tenant '{tenant}' and gateway '{gateway}'")]
    DuplicateCaller { tenant: String, gateway: String },
}

/// The console gateway's registered private xkey.
#[derive(Clone)]
pub struct GatewayCallbackXkey(XKey);

impl GatewayCallbackXkey {
    pub fn from_seed(seed: &str) -> Result<Self, CallbackKeyError> {
        XKey::from_seed(seed)
            .map(Self)
            .map_err(|_| CallbackKeyError::GatewaySeed)
    }

    pub fn public_key(&self) -> String {
        self.0.public_key()
    }

    pub fn pin(&self) -> GatewayCallbackXkeyPin {
        GatewayCallbackXkeyPin {
            key: self.0.clone(),
            encoded: self.0.public_key(),
        }
    }

    pub(crate) fn seal(
        &self,
        plaintext: &[u8],
        recipient: &CallbackReceiverKeyPin,
    ) -> Result<Vec<u8>, CallbackKeyError> {
        self.0
            .seal(plaintext, recipient.key())
            .map_err(|_| CallbackKeyError::Seal)
    }

    pub(crate) fn open(&self, sealed: &[u8], sender: &CallbackReceiverKeyPin) -> Result<Vec<u8>, CallbackKeyError> {
        self.0.open(sealed, sender.key()).map_err(|_| CallbackKeyError::Open)
    }
}

impl fmt::Debug for GatewayCallbackXkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("GatewayCallbackXkey")
            .field(&self.0.public_key())
            .finish()
    }
}

/// The console gateway's xkey public half, registered at the receiver.
#[derive(Clone)]
pub struct GatewayCallbackXkeyPin {
    key: XKey,
    encoded: String,
}

impl GatewayCallbackXkeyPin {
    pub fn from_public_key(raw: &str) -> Result<Self, CallbackKeyError> {
        let key = XKey::from_public_key(raw).map_err(|_| CallbackKeyError::GatewayPublicKey)?;
        Ok(Self {
            key,
            encoded: raw.to_owned(),
        })
    }

    pub fn public_key(&self) -> &str {
        &self.encoded
    }

    fn key(&self) -> &XKey {
        &self.key
    }
}

impl PartialEq for GatewayCallbackXkeyPin {
    fn eq(&self, other: &Self) -> bool {
        self.encoded == other.encoded
    }
}

impl Eq for GatewayCallbackXkeyPin {}

impl fmt::Debug for GatewayCallbackXkeyPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("GatewayCallbackXkeyPin").field(&self.encoded).finish()
    }
}

/// The connections service's registered private callback receiver xkey.
#[derive(Clone)]
pub struct CallbackReceiverXkey(XKey);

impl CallbackReceiverXkey {
    pub fn from_seed(seed: &str) -> Result<Self, CallbackKeyError> {
        XKey::from_seed(seed)
            .map(Self)
            .map_err(|_| CallbackKeyError::ReceiverSeed)
    }

    pub fn public_key(&self) -> String {
        self.0.public_key()
    }

    pub fn pin(&self) -> CallbackReceiverKeyPin {
        CallbackReceiverKeyPin {
            key: self.0.clone(),
            encoded: self.0.public_key(),
        }
    }

    pub(crate) fn seal(
        &self,
        plaintext: &[u8],
        recipient: &GatewayCallbackXkeyPin,
    ) -> Result<Vec<u8>, CallbackKeyError> {
        self.0
            .seal(plaintext, recipient.key())
            .map_err(|_| CallbackKeyError::Seal)
    }

    pub(crate) fn open(&self, sealed: &[u8], sender: &GatewayCallbackXkeyPin) -> Result<Vec<u8>, CallbackKeyError> {
        self.0.open(sealed, sender.key()).map_err(|_| CallbackKeyError::Open)
    }
}

impl fmt::Debug for CallbackReceiverXkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CallbackReceiverXkey")
            .field(&self.0.public_key())
            .finish()
    }
}

/// The connections service's receiver xkey public half, registered at the
/// trusted edge. It is never accepted from a callback request.
#[derive(Clone)]
pub struct CallbackReceiverKeyPin {
    key: XKey,
    encoded: String,
}

impl CallbackReceiverKeyPin {
    pub fn from_public_key(raw: &str) -> Result<Self, CallbackKeyError> {
        let key = XKey::from_public_key(raw).map_err(|_| CallbackKeyError::ReceiverPublicKey)?;
        Ok(Self {
            key,
            encoded: raw.to_owned(),
        })
    }

    pub fn public_key(&self) -> &str {
        &self.encoded
    }

    fn key(&self) -> &XKey {
        &self.key
    }
}

impl PartialEq for CallbackReceiverKeyPin {
    fn eq(&self, other: &Self) -> bool {
        self.encoded == other.encoded
    }
}

impl Eq for CallbackReceiverKeyPin {}

impl fmt::Debug for CallbackReceiverKeyPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CallbackReceiverKeyPin").field(&self.encoded).finish()
    }
}

/// One registered gateway caller, bound to exactly one tenant.
#[derive(Clone)]
pub struct RegisteredCallbackCaller {
    tenant_account_id: NatsToken,
    gateway_service_id: NatsToken,
    gateway_xkey: GatewayCallbackXkeyPin,
}

impl RegisteredCallbackCaller {
    pub fn new(
        tenant_account_id: impl AsRef<str>,
        gateway_service_id: impl AsRef<str>,
        gateway_xkey: GatewayCallbackXkeyPin,
    ) -> Result<Self, CallbackRegistrationError> {
        let tenant_account_id =
            NatsToken::new(tenant_account_id).map_err(|error| CallbackRegistrationError::Tenant(error.to_string()))?;
        let gateway_service_id = NatsToken::new(gateway_service_id)
            .map_err(|error| CallbackRegistrationError::GatewayService(error.to_string()))?;
        Ok(Self {
            tenant_account_id,
            gateway_service_id,
            gateway_xkey,
        })
    }

    pub fn tenant_account_id(&self) -> &str {
        self.tenant_account_id.as_str()
    }

    pub fn gateway_service_id(&self) -> &str {
        self.gateway_service_id.as_str()
    }

    pub fn gateway_xkey(&self) -> &GatewayCallbackXkeyPin {
        &self.gateway_xkey
    }
}

impl fmt::Debug for RegisteredCallbackCaller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisteredCallbackCaller")
            .field("tenant_account_id", &self.tenant_account_id)
            .field("gateway_service_id", &self.gateway_service_id)
            .field("gateway_xkey", &self.gateway_xkey)
            .finish()
    }
}

/// Authoritative source of the gateway callers the connections service
/// admits. Production must back this with the live gateway registry.
pub trait CallbackCallerRegistry: Send + Sync {
    fn lookup(&self, tenant_account_id: &str, gateway_service_id: &str) -> Option<RegisteredCallbackCaller>;
}

/// Fixed registry for a closed deployment or tests.
#[derive(Clone, Debug, Default)]
pub struct StaticCallbackCallerRegistry {
    entries: BTreeMap<(String, String), RegisteredCallbackCaller>,
}

impl StaticCallbackCallerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, caller: RegisteredCallbackCaller) -> Result<(), CallbackRegistrationError> {
        let key = (
            caller.tenant_account_id().to_owned(),
            caller.gateway_service_id().to_owned(),
        );
        if self.entries.contains_key(&key) {
            return Err(CallbackRegistrationError::DuplicateCaller {
                tenant: key.0,
                gateway: key.1,
            });
        }
        self.entries.insert(key, caller);
        Ok(())
    }
}

impl CallbackCallerRegistry for StaticCallbackCallerRegistry {
    fn lookup(&self, tenant_account_id: &str, gateway_service_id: &str) -> Option<RegisteredCallbackCaller> {
        self.entries
            .get(&(tenant_account_id.to_owned(), gateway_service_id.to_owned()))
            .cloned()
    }
}
