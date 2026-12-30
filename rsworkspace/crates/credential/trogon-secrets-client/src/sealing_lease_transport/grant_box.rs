use nkeys::XKey;
use zeroize::Zeroizing;

use super::constants::{MAX_GRANT_BYTES, MAX_XKEY_BOX_BYTES, MIN_XKEY_BOX_BYTES, XKV1_PREFIX};
use crate::ServiceXkey;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GrantBoxError {
    Unseal,
    TooLarge,
}

pub(crate) fn xkv1_box_framing_ok(sealed: &[u8]) -> bool {
    sealed.starts_with(XKV1_PREFIX) && sealed.len() >= MIN_XKEY_BOX_BYTES && sealed.len() <= MAX_XKEY_BOX_BYTES
}

pub(crate) fn open_xkv1_grant(
    requester: &XKey,
    service: &ServiceXkey,
    sealed: &[u8],
) -> Result<Zeroizing<Vec<u8>>, GrantBoxError> {
    let opened = Zeroizing::new(
        requester
            .open(sealed, service.key())
            .map_err(|_| GrantBoxError::Unseal)?,
    );
    if opened.len() > MAX_GRANT_BYTES {
        return Err(GrantBoxError::TooLarge);
    }
    Ok(opened)
}
