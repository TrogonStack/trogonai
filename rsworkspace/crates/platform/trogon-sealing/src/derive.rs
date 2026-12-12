use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Salt};
use zeroize::Zeroizing;

use crate::constants::{DEK_LABEL, NAMING_LABEL, SECRET_LEN};
use crate::value::{
    DataKey, DataKeyRef, Generation, LengthPrefixError, LengthPrefixed, NamingKey, SealingAlgorithm, SeriesId, Share,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DeriveKeysError {
    #[error("a key needs at least one share")]
    NoShares,
    #[error("derivation input is too long")]
    LengthPrefix(#[from] LengthPrefixError),
    #[error("HKDF expansion failed")]
    Hkdf(#[source] aws_lc_rs::error::Unspecified),
}

struct OutputLen;

impl KeyType for OutputLen {
    fn len(&self) -> usize {
        SECRET_LEN
    }
}

pub fn derive_keys(
    shares: &[Share],
    algorithm: SealingAlgorithm,
    series_id: &SeriesId,
    generation: Generation,
) -> Result<(DataKey, NamingKey), DeriveKeysError> {
    if shares.is_empty() {
        return Err(DeriveKeysError::NoShares);
    }
    let series = series_id.to_string();

    let mut dek_info = LengthPrefixed::new();
    dek_info
        .push(DEK_LABEL.as_bytes())?
        .push_raw(&algorithm.number().to_be_bytes())
        .push(series.as_bytes())?
        .push_raw(&generation.get().to_be_bytes());

    let mut naming_info = LengthPrefixed::new();
    naming_info
        .push(NAMING_LABEL.as_bytes())?
        .push(series.as_bytes())?
        .push_raw(&generation.get().to_be_bytes());

    let mut ikm = Zeroizing::new(Vec::with_capacity(shares.len() * SECRET_LEN));
    for share in shares {
        ikm.extend_from_slice(share.expose_secret());
    }
    let prk = Salt::new(HKDF_SHA256, &[]).extract(&ikm);

    Ok((
        DataKey::from_zeroizing(
            DataKeyRef::new(series_id.clone(), generation),
            expand(&prk, dek_info.as_bytes())?,
        ),
        NamingKey::from_zeroizing(expand(&prk, naming_info.as_bytes())?),
    ))
}

pub fn derive_data_key(
    shares: &[Share],
    algorithm: SealingAlgorithm,
    series_id: &SeriesId,
    generation: Generation,
) -> Result<DataKey, DeriveKeysError> {
    derive_keys(shares, algorithm, series_id, generation).map(|(data_key, _)| data_key)
}

fn expand(prk: &aws_lc_rs::hkdf::Prk, info: &[u8]) -> Result<Zeroizing<[u8; SECRET_LEN]>, DeriveKeysError> {
    let mut out = Zeroizing::new([0u8; SECRET_LEN]);
    prk.expand(&[info], OutputLen)
        .and_then(|okm| okm.fill(out.as_mut_slice()))
        .map_err(DeriveKeysError::Hkdf)?;
    Ok(out)
}
