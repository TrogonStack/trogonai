use crate::{
    AuthenticatedBinding, JwsAlgorithm, KeyOperationError, KeyRef, KeyUseDenialReason, KeyVersion,
    ReadVerificationKeys, SignJws, SigningInput, VerificationKey,
};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigningConformanceCase {
    BindingSubstitution,
    UnknownVersion,
}

#[derive(Debug, thiserror::Error)]
pub enum SigningConformanceError<E: std::error::Error + 'static> {
    #[error("conformance fixtures must select distinct keys and bindings")]
    AliasedFixture,
    #[error("the harness could not build its own fixture values")]
    FixtureInvariant,
    #[error("valid verification-key read failed")]
    Read(#[source] E),
    #[error("valid signing control failed")]
    Sign(#[source] E),
    #[error("a signing key published no versions")]
    NoVersions,
    #[error("published versions are not strictly increasing")]
    VersionOrder,
    #[error("a signature reported version {reported} when version {requested} was requested")]
    VersionMismatch { requested: u32, reported: u32 },
    #[error("version {0}'s published key rejected its own signature")]
    SignatureRejected(u32),
    #[error("a signature verified under a different version's published key")]
    CrossVersionAccepted,
    #[error("a signature verified under another key's published key")]
    OtherKeyAccepted,
    #[error("a signature verified over altered input")]
    TamperingAccepted,
    #[error("negative case {case:?} returned an inadmissible refusal: {failure}")]
    UnexpectedRefusal {
        case: SigningConformanceCase,
        failure: KeyOperationError,
        #[source]
        source: E,
    },
    #[error("negative case {0:?} was accepted")]
    Accepted(SigningConformanceCase),
}

// Checks what a JWS issuer relies on: every published version verifies its
// own signatures and nothing else's, the requested version is the one used,
// and the binding and version gates refuse with a typed reason.
pub async fn check_signing_conformance<T>(
    adapter: &T,
    key: &KeyRef,
    other_key: &KeyRef,
    binding: &AuthenticatedBinding,
    other_binding: &AuthenticatedBinding,
    classify: impl Fn(&<T as SignJws>::Error) -> KeyOperationError,
) -> Result<(), SigningConformanceError<<T as SignJws>::Error>>
where
    T: SignJws + ReadVerificationKeys<Error = <T as SignJws>::Error>,
{
    // A signature carries no associated data, so only tenant and purpose
    // separate bindings here; a fixture differing in resource alone proves nothing.
    if key == other_key || (binding.tenant() == other_binding.tenant() && binding.purpose() == other_binding.purpose())
    {
        return Err(SigningConformanceError::AliasedFixture);
    }
    let published = read(adapter, key, binding).await?;
    let others = read(adapter, other_key, binding).await?;
    let input = SigningInput::new(b"eyJhbGciOiJFUzI1NiJ9.eyJzdWIiOiJjb25mb3JtYW5jZSJ9".to_vec())
        .map_err(|_| SigningConformanceError::FixtureInvariant)?;
    for current in &published {
        let signature = adapter
            .sign_jws(key, current.version(), &input, binding)
            .await
            .map_err(SigningConformanceError::Sign)?;
        if signature.version() != current.version() {
            return Err(SigningConformanceError::VersionMismatch {
                requested: current.version().get(),
                reported: signature.version().get(),
            });
        }
        if !verifies(current, input.as_bytes(), signature.as_bytes()) {
            return Err(SigningConformanceError::SignatureRejected(current.version().get()));
        }
        let mut altered = input.as_bytes().to_vec();
        altered[0] ^= 1;
        if verifies(current, &altered, signature.as_bytes()) {
            return Err(SigningConformanceError::TamperingAccepted);
        }
        if published
            .iter()
            .filter(|other| other.version() != current.version())
            .any(|other| verifies(other, input.as_bytes(), signature.as_bytes()))
        {
            return Err(SigningConformanceError::CrossVersionAccepted);
        }
        if others
            .iter()
            .any(|other| verifies(other, input.as_bytes(), signature.as_bytes()))
        {
            return Err(SigningConformanceError::OtherKeyAccepted);
        }
    }
    let latest = published.last().ok_or(SigningConformanceError::NoVersions)?.version();
    refuse(
        adapter.sign_jws(key, latest, &input, other_binding).await,
        SigningConformanceCase::BindingSubstitution,
        &classify,
        KeyOperationError::BindingMismatch,
    )?;
    let unknown = latest
        .get()
        .checked_add(1)
        .and_then(|next| KeyVersion::new(next).ok())
        .ok_or(SigningConformanceError::FixtureInvariant)?;
    refuse(
        adapter.sign_jws(key, unknown, &input, binding).await,
        SigningConformanceCase::UnknownVersion,
        &classify,
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied),
    )?;
    Ok(())
}

async fn read<T>(
    adapter: &T,
    key: &KeyRef,
    binding: &AuthenticatedBinding,
) -> Result<Vec<VerificationKey>, SigningConformanceError<<T as SignJws>::Error>>
where
    T: SignJws + ReadVerificationKeys<Error = <T as SignJws>::Error>,
{
    let keys = adapter
        .verification_keys(key, binding)
        .await
        .map_err(SigningConformanceError::Read)?;
    if keys.is_empty() {
        return Err(SigningConformanceError::NoVersions);
    }
    if keys.windows(2).any(|pair| pair[0].version() >= pair[1].version()) {
        return Err(SigningConformanceError::VersionOrder);
    }
    Ok(keys)
}

fn refuse<T, E: std::error::Error + 'static>(
    result: Result<T, E>,
    case: SigningConformanceCase,
    classify: &impl Fn(&E) -> KeyOperationError,
    expected: KeyOperationError,
) -> Result<(), SigningConformanceError<E>> {
    match result {
        Ok(_) => Err(SigningConformanceError::Accepted(case)),
        Err(source) => {
            let failure = classify(&source);
            if failure == expected {
                Ok(())
            } else {
                Err(SigningConformanceError::UnexpectedRefusal { case, failure, source })
            }
        }
    }
}

fn verifies(key: &VerificationKey, input: &[u8], signature: &[u8]) -> bool {
    match key.algorithm() {
        JwsAlgorithm::Es256 => UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key.spki_der())
            .verify(input, signature)
            .is_ok(),
    }
}
