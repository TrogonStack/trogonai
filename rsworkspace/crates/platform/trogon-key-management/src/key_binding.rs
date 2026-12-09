use crate::{
    KeyAdmission, KeyBackendLifecycle, KeyCapability, KeyOperationError, KeyPurpose, KeyRef, KeyState, KeyUsage,
    KeyUseDenialReason, TenantId,
};

/// One key's admitted custody facts, resolved from authoritative state. The
/// binding is immutable for a KeyRef; lifecycle, admission and observed key
/// state are the live dimensions the service checks before every provider
/// call (ADR#0030 Decisions 3, 4 and 6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyBinding {
    key_ref: KeyRef,
    tenant: TenantId,
    purpose: KeyPurpose,
    state: KeyState,
    admission: KeyAdmission,
    lifecycle: KeyBackendLifecycle,
    capabilities: Vec<KeyCapability>,
}

impl KeyBinding {
    pub fn new(
        key_ref: KeyRef,
        tenant: TenantId,
        purpose: KeyPurpose,
        state: KeyState,
        admission: KeyAdmission,
        lifecycle: KeyBackendLifecycle,
        capabilities: Vec<KeyCapability>,
    ) -> Self {
        Self {
            key_ref,
            tenant,
            purpose,
            state,
            admission,
            lifecycle,
            capabilities,
        }
    }

    pub fn key_ref(&self) -> &KeyRef {
        &self.key_ref
    }

    pub fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    pub fn purpose(&self) -> &KeyPurpose {
        &self.purpose
    }

    pub fn state(&self) -> KeyState {
        self.state
    }

    pub fn admission(&self) -> KeyAdmission {
        self.admission
    }

    pub fn lifecycle(&self) -> KeyBackendLifecycle {
        self.lifecycle
    }

    pub fn capabilities(&self) -> &[KeyCapability] {
        &self.capabilities
    }

    /// Applies the fixed admission order of ADR#0030 Decision 6: resolve the
    /// reference's tenant/purpose, require an active registration, check
    /// admission, then apply capability and key-state gates. No provider call
    /// may happen before this succeeds.
    pub fn authorize(&self, tenant: &TenantId, purpose: &KeyPurpose, usage: KeyUsage) -> Result<(), KeyOperationError> {
        if &self.tenant != tenant || &self.purpose != purpose {
            return Err(KeyOperationError::BindingMismatch);
        }
        if self.lifecycle != KeyBackendLifecycle::Active {
            return Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendNotActive));
        }
        if self.admission == KeyAdmission::Paused {
            return Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused));
        }
        if !self.capabilities.contains(&KeyCapability::EnvelopeWrapping) {
            return Err(KeyOperationError::UnsupportedCapability);
        }
        if !self.state.permits(usage) {
            return Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState));
        }
        Ok(())
    }
}
