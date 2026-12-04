use trogon_sandbox_contract::TenantId;

use crate::aad_field::push_field;

/// What a data key wrapped under the root key is bound to: the tenant whose records it seals.
///
/// [`KmsProvider`](crate::KmsProvider) takes this instead of raw additional authenticated data, so every wrap
/// and unwrap names a tenant and the bytes are built in one place. A record moved to another tenant cannot be
/// unwrapped.
#[derive(Debug, Clone, Copy)]
pub struct KeyBinding<'a> {
    tenant: &'a TenantId,
}

impl<'a> KeyBinding<'a> {
    pub fn new(tenant: &'a TenantId) -> Self {
        Self { tenant }
    }

    /// The additional authenticated data for the wrap: the tenant, length-prefixed under a domain label. A
    /// provider authenticates these bytes without storing them, for example as a managed key service's
    /// encryption context.
    pub fn aad(&self) -> Vec<u8> {
        let mut out = Vec::new();
        push_field(&mut out, b"sandbox.credential.wrap.v2");
        push_field(&mut out, self.tenant.as_str().as_bytes());
        out
    }
}
