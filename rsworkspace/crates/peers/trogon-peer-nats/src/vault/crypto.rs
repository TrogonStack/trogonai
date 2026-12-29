use aws_lc_rs::aead::{AES_256_GCM, Aad, Nonce, RandomizedNonceKey};
use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Salt};
use aws_lc_rs::hmac;
use zeroize::Zeroizing;

use super::error::PeerVaultError;

use super::constants::{
    CONTENT_AAD_LABEL, CONTENT_KEY_INFO, ENVELOPE_VERSION, FINGERPRINT_KEY_INFO, KEY_LEN, LOCATOR_KEY_INFO,
    LOCATOR_LABEL, NONCE_LEN, PRESENTATION_AAD_LABEL, PRESENTATION_KEY_INFO, SEMANTIC_LABEL,
};
struct OutputLen;

impl KeyType for OutputLen {
    fn len(&self) -> usize {
        KEY_LEN
    }
}

#[derive(Clone)]
pub(super) struct VaultKeys {
    content: Zeroizing<[u8; KEY_LEN]>,
    fingerprint: Zeroizing<[u8; KEY_LEN]>,
    locator: Zeroizing<[u8; KEY_LEN]>,
    presentation: Zeroizing<[u8; KEY_LEN]>,
}

impl VaultKeys {
    pub(super) fn derive(master_key: &[u8; KEY_LEN], tenant: &str) -> Result<Self, PeerVaultError> {
        Ok(Self {
            content: expand(master_key, CONTENT_KEY_INFO, tenant)?,
            fingerprint: expand(master_key, FINGERPRINT_KEY_INFO, tenant)?,
            locator: expand(master_key, LOCATOR_KEY_INFO, tenant)?,
            presentation: expand(master_key, PRESENTATION_KEY_INFO, tenant)?,
        })
    }

    pub(super) fn seal_content(
        &self,
        tenant: &str,
        locator: &str,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, PeerVaultError> {
        let aad = content_aad(tenant, locator)?;
        seal(&self.content, &aad, plaintext)
    }

    pub(super) fn open_content(
        &self,
        tenant: &str,
        locator: &str,
        envelope: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, PeerVaultError> {
        let aad = content_aad(tenant, locator)?;
        open(&self.content, &aad, envelope)
    }

    pub(super) fn seal_presentation(
        &self,
        tenant: &str,
        peer: &str,
        batch: &str,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, PeerVaultError> {
        let aad = presentation_aad(tenant, peer, batch)?;
        seal(&self.presentation, &aad, plaintext)
    }

    pub(super) fn open_presentation(
        &self,
        tenant: &str,
        peer: &str,
        batch: &str,
        envelope: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, PeerVaultError> {
        let aad = presentation_aad(tenant, peer, batch)?;
        open(&self.presentation, &aad, envelope)
    }

    pub(super) fn semantic_fingerprint(&self, tenant: &str, plaintext: &[u8]) -> Result<[u8; KEY_LEN], PeerVaultError> {
        let mut message = length_prefixed(SEMANTIC_LABEL)?;
        push_lp(&mut message, tenant.as_bytes())?;
        message.extend_from_slice(plaintext);
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.fingerprint.as_ref());
        let tag = hmac::sign(&key, &message);
        let mut out = [0u8; KEY_LEN];
        out.copy_from_slice(tag.as_ref());
        Ok(out)
    }

    pub(super) fn send_locator(
        &self,
        tenant: &str,
        peer: &str,
        key: &str,
        fingerprint: &[u8; KEY_LEN],
    ) -> Result<[u8; KEY_LEN], PeerVaultError> {
        let mut message = length_prefixed(LOCATOR_LABEL)?;
        push_lp(&mut message, tenant.as_bytes())?;
        push_lp(&mut message, peer.as_bytes())?;
        push_lp(&mut message, key.as_bytes())?;
        push_lp(&mut message, fingerprint)?;
        let mac_key = hmac::Key::new(hmac::HMAC_SHA256, self.locator.as_ref());
        let tag = hmac::sign(&mac_key, &message);
        let mut out = [0u8; KEY_LEN];
        out.copy_from_slice(tag.as_ref());
        Ok(out)
    }
}

pub(super) fn lowercase_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn expand(
    master_key: &[u8; KEY_LEN],
    purpose: &[u8],
    tenant: &str,
) -> Result<Zeroizing<[u8; KEY_LEN]>, PeerVaultError> {
    let mut info = length_prefixed(purpose)?;
    push_lp(&mut info, tenant.as_bytes())?;
    let prk = Salt::new(HKDF_SHA256, &[]).extract(master_key);
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    prk.expand(&[&info], OutputLen)
        .and_then(|okm| okm.fill(out.as_mut_slice()))
        .map_err(|_| PeerVaultError::Crypto)?;
    Ok(out)
}

fn seal(key: &[u8; KEY_LEN], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, PeerVaultError> {
    let aead = RandomizedNonceKey::new(&AES_256_GCM, key).map_err(|_| PeerVaultError::Crypto)?;
    let mut in_out = Zeroizing::new(Vec::with_capacity(plaintext.len() + AES_256_GCM.tag_len()));
    in_out.extend_from_slice(plaintext);
    let nonce = aead
        .seal_in_place_append_tag(Aad::from(aad), &mut *in_out)
        .map_err(|_| PeerVaultError::Crypto)?;
    let mut envelope = Vec::with_capacity(1 + NONCE_LEN + in_out.len());
    envelope.push(ENVELOPE_VERSION);
    envelope.extend_from_slice(nonce.as_ref());
    envelope.extend_from_slice(&in_out);
    Ok(envelope)
}

fn open(key: &[u8; KEY_LEN], aad: &[u8], envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>, PeerVaultError> {
    if envelope.len() < 1 + NONCE_LEN + AES_256_GCM.tag_len() || envelope[0] != ENVELOPE_VERSION {
        return Err(PeerVaultError::Crypto);
    }
    let mut nonce_bytes = [0u8; NONCE_LEN];
    nonce_bytes.copy_from_slice(&envelope[1..1 + NONCE_LEN]);
    let aead = RandomizedNonceKey::new(&AES_256_GCM, key).map_err(|_| PeerVaultError::Crypto)?;
    let mut in_out = Zeroizing::new(envelope[1 + NONCE_LEN..].to_vec());
    let plaintext_len = aead
        .open_in_place(Nonce::from(&nonce_bytes), Aad::from(aad), in_out.as_mut_slice())
        .map_err(|_| PeerVaultError::Crypto)?
        .len();
    in_out.truncate(plaintext_len);
    Ok(in_out)
}

fn content_aad(tenant: &str, locator: &str) -> Result<Vec<u8>, PeerVaultError> {
    let mut aad = length_prefixed(CONTENT_AAD_LABEL)?;
    push_lp(&mut aad, tenant.as_bytes())?;
    push_lp(&mut aad, locator.as_bytes())?;
    Ok(aad)
}

fn presentation_aad(tenant: &str, peer: &str, batch: &str) -> Result<Vec<u8>, PeerVaultError> {
    let mut aad = length_prefixed(PRESENTATION_AAD_LABEL)?;
    push_lp(&mut aad, tenant.as_bytes())?;
    push_lp(&mut aad, peer.as_bytes())?;
    push_lp(&mut aad, batch.as_bytes())?;
    Ok(aad)
}

fn length_prefixed(value: &[u8]) -> Result<Vec<u8>, PeerVaultError> {
    let mut out = Vec::new();
    push_lp(&mut out, value)?;
    Ok(out)
}

fn push_lp(out: &mut Vec<u8>, value: &[u8]) -> Result<(), PeerVaultError> {
    let len = u32::try_from(value.len()).map_err(|_| PeerVaultError::Crypto)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value);
    Ok(())
}
