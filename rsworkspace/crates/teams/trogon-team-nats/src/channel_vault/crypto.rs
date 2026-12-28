use aws_lc_rs::aead::{AES_256_GCM, Aad, Nonce, RandomizedNonceKey};
use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Salt};
use aws_lc_rs::hmac;
use zeroize::Zeroizing;

use super::constants::{
    CONTENT_AAD_LABEL, CONTENT_KEY_INFO, ENVELOPE_VERSION, KEY_LEN, LOCATOR_KEY_INFO, LOCATOR_LABEL, NONCE_LEN,
};
use super::error::ChannelVaultError;

struct OutputLen;

impl KeyType for OutputLen {
    fn len(&self) -> usize {
        KEY_LEN
    }
}

#[derive(Clone)]
pub(super) struct VaultKeys {
    content: Zeroizing<[u8; KEY_LEN]>,
    locator: Zeroizing<[u8; KEY_LEN]>,
}

impl VaultKeys {
    pub(super) fn derive(master_key: &[u8; KEY_LEN], tenant: &str) -> Result<Self, ChannelVaultError> {
        Ok(Self {
            content: expand(master_key, CONTENT_KEY_INFO, tenant)?,
            locator: expand(master_key, LOCATOR_KEY_INFO, tenant)?,
        })
    }

    pub(super) fn locator(
        &self,
        tenant: &str,
        stream: &str,
        sender: &str,
        message_id: &str,
    ) -> Result<[u8; KEY_LEN], ChannelVaultError> {
        let mut message = length_prefixed(LOCATOR_LABEL)?;
        push_lp(&mut message, tenant.as_bytes())?;
        push_lp(&mut message, stream.as_bytes())?;
        push_lp(&mut message, sender.as_bytes())?;
        push_lp(&mut message, message_id.as_bytes())?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.locator.as_ref());
        let tag = hmac::sign(&key, &message);
        let mut out = [0u8; KEY_LEN];
        out.copy_from_slice(tag.as_ref());
        Ok(out)
    }

    pub(super) fn seal_content(
        &self,
        tenant: &str,
        stream: &str,
        sender: &str,
        message_id: &str,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, ChannelVaultError> {
        let aad = content_aad(tenant, stream, sender, message_id)?;
        seal(&self.content, &aad, plaintext)
    }

    pub(super) fn open_content(
        &self,
        tenant: &str,
        stream: &str,
        sender: &str,
        message_id: &str,
        envelope: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, ChannelVaultError> {
        let aad = content_aad(tenant, stream, sender, message_id)?;
        open(&self.content, &aad, envelope)
    }
}

fn expand(
    master_key: &[u8; KEY_LEN],
    purpose: &[u8],
    tenant: &str,
) -> Result<Zeroizing<[u8; KEY_LEN]>, ChannelVaultError> {
    let mut info = length_prefixed(purpose)?;
    push_lp(&mut info, tenant.as_bytes())?;
    let prk = Salt::new(HKDF_SHA256, &[]).extract(master_key);
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    prk.expand(&[&info], OutputLen)
        .and_then(|okm| okm.fill(out.as_mut_slice()))
        .map_err(|_| ChannelVaultError::Crypto)?;
    Ok(out)
}

fn seal(key: &[u8; KEY_LEN], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, ChannelVaultError> {
    let aead = RandomizedNonceKey::new(&AES_256_GCM, key).map_err(|_| ChannelVaultError::Crypto)?;
    let mut in_out = Zeroizing::new(Vec::with_capacity(plaintext.len() + AES_256_GCM.tag_len()));
    in_out.extend_from_slice(plaintext);
    let nonce = aead
        .seal_in_place_append_tag(Aad::from(aad), &mut *in_out)
        .map_err(|_| ChannelVaultError::Crypto)?;
    let mut envelope = Vec::with_capacity(1 + NONCE_LEN + in_out.len());
    envelope.push(ENVELOPE_VERSION);
    envelope.extend_from_slice(nonce.as_ref());
    envelope.extend_from_slice(&in_out);
    Ok(envelope)
}

fn open(key: &[u8; KEY_LEN], aad: &[u8], envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>, ChannelVaultError> {
    if envelope.len() < 1 + NONCE_LEN + AES_256_GCM.tag_len() || envelope[0] != ENVELOPE_VERSION {
        return Err(ChannelVaultError::Crypto);
    }
    let mut nonce_bytes = [0u8; NONCE_LEN];
    nonce_bytes.copy_from_slice(&envelope[1..1 + NONCE_LEN]);
    let aead = RandomizedNonceKey::new(&AES_256_GCM, key).map_err(|_| ChannelVaultError::Crypto)?;
    let mut in_out = Zeroizing::new(envelope[1 + NONCE_LEN..].to_vec());
    let plaintext_len = aead
        .open_in_place(Nonce::from(&nonce_bytes), Aad::from(aad), in_out.as_mut_slice())
        .map_err(|_| ChannelVaultError::Crypto)?
        .len();
    in_out.truncate(plaintext_len);
    Ok(in_out)
}

fn content_aad(tenant: &str, stream: &str, sender: &str, message_id: &str) -> Result<Vec<u8>, ChannelVaultError> {
    let mut aad = length_prefixed(CONTENT_AAD_LABEL)?;
    push_lp(&mut aad, tenant.as_bytes())?;
    push_lp(&mut aad, stream.as_bytes())?;
    push_lp(&mut aad, sender.as_bytes())?;
    push_lp(&mut aad, message_id.as_bytes())?;
    Ok(aad)
}

fn length_prefixed(value: &[u8]) -> Result<Vec<u8>, ChannelVaultError> {
    let mut out = Vec::new();
    push_lp(&mut out, value)?;
    Ok(out)
}

fn push_lp(out: &mut Vec<u8>, value: &[u8]) -> Result<(), ChannelVaultError> {
    let len = u32::try_from(value.len()).map_err(|_| ChannelVaultError::Crypto)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value);
    Ok(())
}
