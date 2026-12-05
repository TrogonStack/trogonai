use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::Message as _;
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::admin::{AdminContext, AdminNamespace, AdminParent};

const MAX_TOKEN_LEN: usize = 4096;
const MAC_LEN: usize = 32;

pub struct PageCursorKey(Zeroizing<[u8; 32]>);

impl PageCursorKey {
    pub fn new(secret: Zeroizing<[u8; 32]>) -> Self {
        Self(secret)
    }

    pub(crate) fn seal(
        &self,
        context: &AdminContext,
        parent: &AdminParent,
        position: &str,
        expires_at: i64,
    ) -> Result<String, PageCursorError> {
        let mut payload = expires_at.to_be_bytes().to_vec();
        payload.extend_from_slice(position.as_bytes());
        let mut mac = self.mac(context, parent)?;
        mac.update(&payload);
        payload.extend_from_slice(&mac.finalize().into_bytes());
        let token = URL_SAFE_NO_PAD.encode(payload);
        if token.len() > MAX_TOKEN_LEN {
            return Err(PageCursorError::TooLong);
        }
        Ok(token)
    }

    pub(crate) fn open(
        &self,
        context: &AdminContext,
        parent: &AdminParent,
        token: &str,
        now: i64,
    ) -> Result<(String, i64), PageCursorError> {
        if token.len() > MAX_TOKEN_LEN {
            return Err(PageCursorError::InvalidToken);
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(token)
            .map_err(|_| PageCursorError::InvalidToken)?;
        let tag_offset = bytes.len().checked_sub(MAC_LEN).ok_or(PageCursorError::InvalidToken)?;
        let (payload, tag) = bytes.split_at(tag_offset);
        let mut mac = self.mac(context, parent)?;
        mac.update(payload);
        mac.verify_slice(tag).map_err(|_| PageCursorError::InvalidToken)?;
        let (expiry, position) = payload.split_first_chunk::<8>().ok_or(PageCursorError::InvalidToken)?;
        let expires_at = i64::from_be_bytes(*expiry);
        if now >= expires_at {
            return Err(PageCursorError::Expired);
        }
        let position = std::str::from_utf8(position).map_err(|_| PageCursorError::InvalidToken)?;
        Ok((position.to_owned(), expires_at))
    }

    fn mac(&self, context: &AdminContext, parent: &AdminParent) -> Result<Hmac<Sha256>, PageCursorError> {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.0.as_ref()).map_err(|_| PageCursorError::InvalidKey)?;
        mac.update(b"connector.admin.page.v1");
        match &context.namespace {
            AdminNamespace::Platform => mac.update(&[0]),
            AdminNamespace::Tenant(tenant) => {
                mac.update(&[1]);
                update_component(&mut mac, tenant.as_bytes());
            }
        }
        update_component(&mut mac, context.principal.as_bytes());
        match parent {
            AdminParent::Catalog(parent) => {
                mac.update(&[0]);
                update_component(&mut mac, &parent.encode_to_vec());
            }
            AdminParent::App(parent) => {
                mac.update(&[1]);
                update_component(&mut mac, &parent.encode_to_vec());
            }
            AdminParent::Connection(parent) => {
                mac.update(&[2]);
                update_component(&mut mac, &parent.encode_to_vec());
            }
        }
        Ok(mac)
    }
}

fn update_component(mac: &mut Hmac<Sha256>, bytes: &[u8]) {
    mac.update(&(bytes.len() as u64).to_be_bytes());
    mac.update(bytes);
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PageCursorError {
    #[error("page token is invalid for this collection and caller")]
    InvalidToken,
    #[error("page token expired")]
    Expired,
    #[error("page token exceeds the supported size")]
    TooLong,
    #[error("page cursor key is invalid")]
    InvalidKey,
}
