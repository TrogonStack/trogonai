use super::checkpoint_key::CheckpointKey;
use super::checkpoint_key_error::CheckpointKeyError;
use super::checkpoint_policy::CheckpointPolicy::{AllowPlaintext, RequireEncrypted};
use super::constants::{ENCRYPTION_ANNOTATION, KEY_ID_ANNOTATION};
use super::encryption::{CheckpointKeys, CheckpointOpenError};
use super::format::CheckpointFormat;
use super::*;
use zeroize::Zeroizing;

#[test]
fn extraction_rejects_link_entries() -> anyhow::Result<()> {
    let dir = checkpoint_scratch_dir()?;
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_mode(0o777);
    tar.append_link(&mut header, "checkpoint/linked", "../outside")?;
    let archive = gzip_checkpoint(&tar.into_inner()?)?;
    assert!(untar_checkpoint(&archive, dir.path()).is_err());
    assert!(dir.path().join("checkpoint/linked").symlink_metadata().is_err());
    Ok(())
}

#[test]
fn checkpoint_format_round_trip_and_unknown_version() -> anyhow::Result<()> {
    let mut annotations = BTreeMap::new();
    assert_eq!(CheckpointFormat::read(&annotations)?, CheckpointFormat::Processes);
    CheckpointFormat::WritableLayer.annotate(&mut annotations);
    assert_eq!(CheckpointFormat::read(&annotations)?, CheckpointFormat::WritableLayer);
    for version in annotations.values_mut() {
        *version = "unknown".into();
    }
    assert!(CheckpointFormat::read(&annotations).is_err());
    Ok(())
}

fn key(byte: u8) -> CheckpointKey {
    CheckpointKey::from_bytes(Zeroizing::new([byte; 32]))
}

fn sealed(keys: &CheckpointKeys, data: &[u8]) -> anyhow::Result<(Vec<u8>, BTreeMap<String, String>)> {
    let mut layer = checkpoint_layer(data.to_vec(), "trogon-chk-test");
    CheckpointFormat::WritableLayer.annotate(&mut layer.annotations);
    let sealed = keys.seal(layer.data, &mut layer.annotations)?;
    Ok((sealed, layer.annotations))
}

#[test]
fn sealed_checkpoints_open_only_with_their_key_and_annotations() -> anyhow::Result<()> {
    let keys = CheckpointKeys::new(Some(key(1)), vec![], AllowPlaintext)?;
    let (archive, annotations) = sealed(&keys, b"process memory")?;
    assert!(!archive.windows(14).any(|window| window == b"process memory"));
    assert_eq!(
        annotations.get(KEY_ID_ANNOTATION).map(String::as_str),
        Some(key(1).id())
    );
    assert_eq!(keys.open(archive.clone(), &annotations)?, b"process memory");

    let other = CheckpointKeys::new(Some(key(2)), vec![], AllowPlaintext)?;
    assert!(matches!(
        other.open(archive.clone(), &annotations),
        Err(CheckpointOpenError::UnknownKey(_))
    ));
    let mut renamed = annotations.clone();
    renamed.insert(CHECKPOINT_NAME_ANNOTATION.into(), "trogon-chk-other".into());
    assert!(matches!(
        keys.open(archive.clone(), &renamed),
        Err(CheckpointOpenError::Authentication)
    ));
    let mut tampered = archive.clone();
    if let Some(last) = tampered.last_mut() {
        *last ^= 1;
    }
    assert!(matches!(
        keys.open(tampered, &annotations),
        Err(CheckpointOpenError::Authentication)
    ));
    assert!(matches!(
        keys.open(archive[..20].to_vec(), &annotations),
        Err(CheckpointOpenError::Truncated)
    ));
    Ok(())
}

#[test]
fn each_seal_uses_a_fresh_archive_key() -> anyhow::Result<()> {
    let keys = CheckpointKeys::new(Some(key(1)), vec![], AllowPlaintext)?;
    let (first, _) = sealed(&keys, b"same bytes")?;
    let (second, _) = sealed(&keys, b"same bytes")?;
    assert_ne!(first, second);
    Ok(())
}

#[test]
fn rotated_keys_still_open_older_checkpoints() -> anyhow::Result<()> {
    let old = CheckpointKeys::new(Some(key(1)), vec![], AllowPlaintext)?;
    let (archive, annotations) = sealed(&old, b"before rotation")?;
    let rotated = CheckpointKeys::new(Some(key(2)), vec![key(1)], RequireEncrypted)?;
    assert_eq!(rotated.open(archive, &annotations)?, b"before rotation");
    Ok(())
}

#[test]
fn plaintext_checkpoints_pass_unless_encryption_is_required() -> anyhow::Result<()> {
    let annotations = checkpoint_layer(Vec::new(), "trogon-chk-test").annotations;
    assert_eq!(
        CheckpointKeys::default().open(b"legacy".to_vec(), &annotations)?,
        b"legacy"
    );
    let unsealed = CheckpointKeys::default();
    let (archive, unsealed_annotations) = sealed(&unsealed, b"no key")?;
    assert_eq!(archive, b"no key");
    assert!(!unsealed_annotations.contains_key(ENCRYPTION_ANNOTATION));
    let strict = CheckpointKeys::new(Some(key(1)), vec![], RequireEncrypted)?;
    assert!(matches!(
        strict.open(b"legacy".to_vec(), &annotations),
        Err(CheckpointOpenError::Plaintext)
    ));
    assert!(matches!(
        CheckpointKeys::new(None, vec![key(1)], RequireEncrypted),
        Err(CheckpointKeyError::RequiredWithoutKey)
    ));
    Ok(())
}

#[test]
fn key_files_must_hold_a_hex_key() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let good = dir.path().join("good");
    std::fs::write(&good, format!("{}\n", "ab".repeat(32)))?;
    assert_eq!(CheckpointKey::load(&good)?.id().len(), 16);
    let short = dir.path().join("short");
    std::fs::write(&short, "abcd")?;
    assert!(CheckpointKey::load(&short).is_err());
    Ok(())
}

/// Sealed by the RustCrypto AES-256-GCM this worker used before AWS-LC, with
/// key `[1; 32]`, salt `[3; 32]` and nonce `[4; 12]`: the format did not
/// change with the cipher, so an archive pushed before still restores.
#[test]
fn an_archive_sealed_before_the_cipher_changed_still_opens() -> anyhow::Result<()> {
    let keys = CheckpointKeys::new(Some(key(1)), vec![], AllowPlaintext)?;
    let (_, annotations) = sealed(&keys, b"")?;
    let mut archive = [3u8; 32].to_vec();
    archive.extend_from_slice(&[4u8; 12]);
    archive.extend_from_slice(&hex::decode(
        "d28f70181f396dd3151cc8c696abe409c501e85a25d07a711cade6b9bb4f",
    )?);
    assert_eq!(keys.open(archive, &annotations)?, b"process memory");
    Ok(())
}
