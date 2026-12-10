//! JWS signing with an OpenBao transit `ecdsa-p256` key.
//!
//! Transit signs with `marshaling_algorithm=jws`, which returns the 64-byte
//! `r || s` JWS encoding instead of DER, at the version the caller names, so a
//! new version can be published to verifiers before it signs anything.

use std::{collections::BTreeMap, time::SystemTime};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use reqwest::{Request, StatusCode};
use serde::{Deserialize, Serialize};
use trogon_key_management::{
    AuthenticatedBinding, JwsAlgorithm, JwsSignature, KeyOperationError, KeyRef, KeyUsage, KeyUseDenialReason,
    KeyVersion, ReadVerificationKeys, SignJws, SigningInput, VerificationKey, authorize_key_use,
};
use zeroize::Zeroizing;

use crate::{AdapterError, ExecuteHttp, OpenBaoTransit, classify_status, operation_path};

use self::constants::{ECDSA_P256_KEY_TYPE, HASH_ALGORITHM, MARSHALING_ALGORITHM, PEM_FOOTER, PEM_HEADER};

mod constants;

impl<H: ExecuteHttp + Sync, V: trogon_key_management::KeyAdmissionView> SignJws for OpenBaoTransit<H, V> {
    type Error = AdapterError<H::Error>;

    async fn sign_jws(
        &self,
        key: &KeyRef,
        version: KeyVersion,
        input: &SigningInput,
        binding: &AuthenticatedBinding,
    ) -> Result<JwsSignature, Self::Error> {
        let encoded = STANDARD.encode(input.as_bytes());
        let body = serde_json::to_vec(&SignRequest {
            input: &encoded,
            key_version: version.get(),
            hash_algorithm: HASH_ALGORITHM,
            marshaling_algorithm: MARSHALING_ALGORITHM,
        })
        .map_err(|_| AdapterError::Decode)?;
        let body = match self.post(key, binding, KeyUsage::Sign, Zeroizing::new(body)).await? {
            Ok(body) => body,
            Err(status) => {
                return Err(AdapterError::Failure(
                    self.sign_refusal(key, binding, version, status).await?,
                ));
            }
        };
        let response: SignResponse<'_> = serde_json::from_slice(&body).map_err(|_| AdapterError::Decode)?;
        signature(response.data.signature, version)
    }
}

impl<H: ExecuteHttp + Sync, V: trogon_key_management::KeyAdmissionView> ReadVerificationKeys for OpenBaoTransit<H, V> {
    type Error = AdapterError<H::Error>;

    async fn verification_keys(
        &self,
        key: &KeyRef,
        binding: &AuthenticatedBinding,
    ) -> Result<Vec<VerificationKey>, Self::Error> {
        self.held_versions(key, binding, KeyUsage::PublishVerificationKeys)
            .await?
            .versions
            .into_iter()
            .map(|(version, entry)| {
                Ok(VerificationKey::new(
                    version,
                    JwsAlgorithm::Es256,
                    spki_der(&entry.public_key)?,
                    created_at(&entry.creation_time)?,
                ))
            })
            .collect()
    }
}

impl<H: ExecuteHttp + Sync, V: trogon_key_management::KeyAdmissionView> OpenBaoTransit<H, V> {
    /// Classifies a refused sign. The input and parameters are validated
    /// before the call, so a 400 names a version that may not sign. OpenBao
    /// answers a version above its latest, or below its minimum encryption
    /// version, with a 500, so a 500 is an outage only if the version may
    /// still sign.
    async fn sign_refusal(
        &self,
        key: &KeyRef,
        binding: &AuthenticatedBinding,
        version: KeyVersion,
        status: StatusCode,
    ) -> Result<KeyOperationError, AdapterError<H::Error>> {
        let may_not_sign = KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied);
        Ok(match status {
            StatusCode::BAD_REQUEST => may_not_sign,
            StatusCode::INTERNAL_SERVER_ERROR => {
                if self
                    .held_versions(key, binding, KeyUsage::Sign)
                    .await?
                    .may_sign(version)
                {
                    KeyOperationError::ProviderUnavailable
                } else {
                    may_not_sign
                }
            }
            status => classify_status(status).unwrap_or(KeyOperationError::InternalFailure),
        })
    }

    /// Every version the provider still holds, oldest first, read only while
    /// `usage` is admitted before and after the read: a pause, retirement or
    /// rebinding during it withholds the result.
    async fn held_versions(
        &self,
        key: &KeyRef,
        binding: &AuthenticatedBinding,
        usage: KeyUsage,
    ) -> Result<HeldVersions, AdapterError<H::Error>> {
        authorize_key_use(&self.admission, key, binding, usage).await?;
        let locator = self.locator(key)?;
        let url = self.api_url(&[
            &locator.mount,
            operation_path(KeyUsage::PublishVerificationKeys),
            &locator.name,
        ])?;
        let mut request = Request::new(reqwest::Method::GET, url);
        self.apply_headers(&mut request)?;
        let body = self.send(request).await?.map_err(|status| {
            AdapterError::Failure(classify_status(status).unwrap_or(KeyOperationError::InternalFailure))
        })?;
        let response: KeyResponse = serde_json::from_slice(&body).map_err(|_| AdapterError::Decode)?;
        if response.data.key_type != ECDSA_P256_KEY_TYPE {
            return Err(AdapterError::Failure(KeyOperationError::UnsupportedCapability));
        }
        let mut versions = BTreeMap::new();
        for (version, entry) in response.data.keys {
            let version = version
                .parse::<u32>()
                .ok()
                .and_then(|version| KeyVersion::new(version).ok())
                .ok_or(AdapterError::Decode)?;
            versions.insert(version, entry);
        }
        authorize_key_use(&self.admission, key, binding, usage).await?;
        Ok(HeldVersions {
            versions,
            min_encryption_version: response.data.min_encryption_version,
        })
    }
}

struct HeldVersions {
    versions: BTreeMap<KeyVersion, KeyEntry>,
    /// Transit's floor for new signatures; 0 means none.
    min_encryption_version: u32,
}

impl HeldVersions {
    fn may_sign(&self, version: KeyVersion) -> bool {
        version.get() >= self.min_encryption_version && self.versions.contains_key(&version)
    }
}

/// Parses `vault:v<version>:<base64url r || s>` and checks it names the
/// version that was asked for.
fn signature<E: std::error::Error + 'static>(
    text: &str,
    requested: KeyVersion,
) -> Result<JwsSignature, AdapterError<E>> {
    let rest = text.strip_prefix("vault:v").ok_or(AdapterError::Decode)?;
    let (version, encoded) = rest.split_once(':').ok_or(AdapterError::Decode)?;
    if version.parse::<u32>().ok() != Some(requested.get()) {
        return Err(AdapterError::Failure(KeyOperationError::InternalFailure));
    }
    let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| AdapterError::Base64)?;
    JwsSignature::new(JwsAlgorithm::Es256, requested, bytes)
        .map_err(|_| AdapterError::Failure(KeyOperationError::InternalFailure))
}

fn spki_der<E: std::error::Error + 'static>(pem: &str) -> Result<Vec<u8>, AdapterError<E>> {
    let body = pem
        .trim()
        .strip_prefix(PEM_HEADER)
        .and_then(|rest| rest.strip_suffix(PEM_FOOTER))
        .ok_or(AdapterError::Decode)?;
    let joined: String = body.split_whitespace().collect();
    STANDARD.decode(joined).map_err(|_| AdapterError::Base64)
}

fn created_at<E: std::error::Error + 'static>(text: &str) -> Result<SystemTime, AdapterError<E>> {
    let timestamp: jiff::Timestamp = text.parse().map_err(|_| AdapterError::Decode)?;
    SystemTime::try_from(timestamp).map_err(|_| AdapterError::Decode)
}

#[derive(Serialize)]
struct SignRequest<'a> {
    input: &'a str,
    key_version: u32,
    hash_algorithm: &'static str,
    marshaling_algorithm: &'static str,
}

#[derive(Deserialize)]
struct SignResponse<'a> {
    #[serde(borrow)]
    data: SignData<'a>,
}

#[derive(Deserialize)]
struct SignData<'a> {
    signature: &'a str,
}

#[derive(Deserialize)]
struct KeyResponse {
    data: KeyData,
}

#[derive(Deserialize)]
struct KeyData {
    #[serde(rename = "type")]
    key_type: String,
    keys: BTreeMap<String, KeyEntry>,
    #[serde(default)]
    min_encryption_version: u32,
}

#[derive(Deserialize)]
struct KeyEntry {
    public_key: String,
    creation_time: String,
}

#[cfg(test)]
mod tests;
