use std::time::SystemTime;

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use trogon_std::{EpochClock, SecretString};
use zeroize::Zeroizing;

use super::{
    CAPSULE_MAX_LIFETIME, CAPSULE_REF_ATTEMPTS, CapsuleAdmission, CapsuleAdmissionError, CapsuleCaller, CapsuleCipher,
    CapsuleScope, CapsuleStore, CapsuleStoreError, SealedCapsule,
};
use crate::{RequesterXkey, SealedValue, Sealer};

/// One admitted open request. `expires_at` is the attempt's expiry; the
/// capsule never outlives it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapsuleOpenRequest {
    scope: CapsuleScope,
    expires_at: SystemTime,
}

impl CapsuleOpenRequest {
    pub fn new(scope: CapsuleScope, expires_at: SystemTime) -> Self {
        Self { scope, expires_at }
    }

    pub fn scope(&self) -> &CapsuleScope {
        &self.scope
    }

    pub fn expires_at(&self) -> SystemTime {
        self.expires_at
    }
}

/// One consume request. The capsule reference names the capsule; the scope and
/// the presented xkey must match what was admitted and stored.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapsuleConsumeRequest {
    capsule_ref: String,
    scope: CapsuleScope,
    requester_xkey: RequesterXkey,
}

impl CapsuleConsumeRequest {
    pub fn new(
        capsule_ref: impl Into<String>,
        scope: CapsuleScope,
        requester_xkey: RequesterXkey,
    ) -> Result<Self, CapsuleConsumeRequestError> {
        let capsule_ref = capsule_ref.into();
        if !is_capsule_ref(&capsule_ref) {
            return Err(CapsuleConsumeRequestError::CapsuleRef);
        }
        Ok(Self {
            capsule_ref,
            scope,
            requester_xkey,
        })
    }

    pub fn capsule_ref(&self) -> &str {
        &self.capsule_ref
    }

    pub fn scope(&self) -> &CapsuleScope {
        &self.scope
    }

    pub fn requester_xkey(&self) -> &RequesterXkey {
        &self.requester_xkey
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CapsuleConsumeRequestError {
    #[error("capsule reference is not an opaque 32-byte reference")]
    CapsuleRef,
}

/// What opening returns: the opaque reference and the public S256 challenge.
/// The verifier is deliberately absent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenedCapsule {
    capsule_ref: String,
    code_challenge: String,
}

impl OpenedCapsule {
    pub fn capsule_ref(&self) -> &str {
        &self.capsule_ref
    }

    pub fn code_challenge(&self) -> &str {
        &self.code_challenge
    }

    pub fn code_challenge_method(&self) -> &'static str {
        "S256"
    }
}

/// What consuming returns: the verifier sealed to the admitted recipient.
pub struct ConsumedCapsule {
    sealed_verifier: SealedValue,
}

impl ConsumedCapsule {
    pub fn sealed_verifier(&self) -> &SealedValue {
        &self.sealed_verifier
    }
}

impl std::fmt::Debug for ConsumedCapsule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsumedCapsule")
            .field("sealed_verifier", &"<sealed>")
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CapsuleError {
    #[error("capsule request is denied")]
    Denied,
    #[error("capsule custody is unavailable")]
    Unavailable,
    #[error("capsule integrity check failed")]
    Integrity,
    #[error("capsule custody failed internally")]
    Internal,
}

/// Opens and consumes PKCE transaction capsules.
///
/// The type parameters are the protected-storage port, the caller admission
/// port, the reply sealer and the clock. Production wiring supplies the
/// JetStream store and the service xkey sealer; tests supply in-memory or
/// real-NATS stores and a fixed clock.
pub struct CapsuleCustody<S, A, X, K> {
    store: S,
    admission: A,
    cipher: CapsuleCipher,
    sealer: X,
    clock: K,
}

impl<S, A, X, K> CapsuleCustody<S, A, X, K>
where
    S: CapsuleStore,
    A: CapsuleAdmission,
    X: Sealer,
    K: EpochClock,
{
    pub fn new(store: S, admission: A, cipher: CapsuleCipher, sealer: X, clock: K) -> Self {
        Self {
            store,
            admission,
            cipher,
            sealer,
            clock,
        }
    }

    /// Generates a verifier, seals it into a new capsule, and returns only the
    /// opaque reference and the S256 challenge.
    pub async fn open(
        &self,
        caller: &CapsuleCaller,
        request: CapsuleOpenRequest,
    ) -> Result<OpenedCapsule, CapsuleError> {
        if caller.tenant() != request.scope.tenant() {
            return Err(CapsuleError::Denied);
        }
        self.admission
            .admit_open(caller, request.scope())
            .await
            .map_err(admission_error)?;
        let now = self.clock.system_time();
        let latest = now.checked_add(CAPSULE_MAX_LIFETIME).ok_or(CapsuleError::Internal)?;
        if request.expires_at <= now || request.expires_at > latest {
            return Err(CapsuleError::Denied);
        }

        let verifier = generate_verifier()?;
        let code_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        for _ in 0..CAPSULE_REF_ATTEMPTS {
            let capsule_ref = generate_capsule_ref()?;
            let record = super::record::CapsuleRecord {
                capsule_ref: capsule_ref.clone(),
                tenant: request.scope.tenant().as_str().to_owned(),
                project: request.scope.project().to_owned(),
                attempt: request.scope.attempt().to_owned(),
                expires_at: request.expires_at,
                verifier: verifier.clone(),
            };
            let sealed = self.cipher.seal(&record).map_err(|_| CapsuleError::Internal)?;
            let sealed = SealedCapsule::new(sealed).map_err(|_| CapsuleError::Internal)?;
            match self.store.create(&capsule_ref, &sealed).await {
                Ok(()) => {
                    return Ok(OpenedCapsule {
                        capsule_ref,
                        code_challenge,
                    });
                }
                Err(CapsuleStoreError::AlreadyExists) => continue,
                Err(_) => return Err(CapsuleError::Unavailable),
            }
        }
        Err(CapsuleError::Internal)
    }

    /// Atomically consumes a capsule and seals its verifier to the admitted
    /// registered recipient.
    ///
    /// An unknown, expired, wrong-scope or already-consumed capsule is
    /// `Denied`. A wrong-scope attempt does not delete the capsule, so the
    /// rightful attempt can still consume it. An expired capsule is removed
    /// once its binding matches. Only the caller that wins the revision delete
    /// receives material.
    pub async fn consume(
        &self,
        caller: &CapsuleCaller,
        request: CapsuleConsumeRequest,
    ) -> Result<ConsumedCapsule, CapsuleError> {
        if caller.tenant() != request.scope.tenant() {
            return Err(CapsuleError::Denied);
        }
        let admitted = self
            .admission
            .admit_consume(caller, request.scope(), request.requester_xkey())
            .await
            .map_err(admission_error)?;
        if admitted.xkey() != request.requester_xkey() {
            return Err(CapsuleError::Denied);
        }

        let Some(stored) = self
            .store
            .read(request.capsule_ref())
            .await
            .map_err(|_| CapsuleError::Unavailable)?
        else {
            return Err(CapsuleError::Denied);
        };
        let record = self
            .cipher
            .open(stored.sealed().as_bytes())
            .map_err(|_| CapsuleError::Integrity)?;
        if record.capsule_ref != request.capsule_ref()
            || record.tenant != request.scope.tenant().as_str()
            || record.project != request.scope.project()
            || record.attempt != request.scope.attempt()
        {
            return Err(CapsuleError::Denied);
        }

        if self.clock.system_time() >= record.expires_at {
            let _ = self
                .store
                .delete_if_revision(request.capsule_ref(), stored.revision())
                .await;
            return Err(CapsuleError::Denied);
        }

        match self
            .store
            .delete_if_revision(request.capsule_ref(), stored.revision())
            .await
        {
            Ok(true) => {}
            Ok(false) => return Err(CapsuleError::Denied),
            Err(_) => return Err(CapsuleError::Unavailable),
        }

        let verifier = SecretString::new(record.verifier.as_str()).map_err(|_| CapsuleError::Internal)?;
        let sealed = self
            .sealer
            .seal(&verifier, admitted.xkey())
            .map_err(|_| CapsuleError::Internal)?;
        Ok(ConsumedCapsule {
            sealed_verifier: sealed,
        })
    }
}

fn admission_error(error: CapsuleAdmissionError) -> CapsuleError {
    match error {
        CapsuleAdmissionError::Denied => CapsuleError::Denied,
        CapsuleAdmissionError::Unavailable => CapsuleError::Unavailable,
    }
}

fn generate_verifier() -> Result<Zeroizing<String>, CapsuleError> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    SystemRandom::new()
        .fill(bytes.as_mut_slice())
        .map_err(|_| CapsuleError::Internal)?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_slice())))
}

fn generate_capsule_ref() -> Result<String, CapsuleError> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| CapsuleError::Internal)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn is_capsule_ref(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}
