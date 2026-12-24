use std::collections::BTreeMap;

use zeroize::Zeroizing;

use super::super::checkpoint_key::CheckpointKey;
use super::super::checkpoint_policy::CheckpointPolicy::AllowPlaintext;
use super::super::encryption::CheckpointKeys;
use super::super::format::CheckpointFormat;
use super::super::{CHECKPOINT_LAYER_ANNOTATION, checkpoint_layer};
use super::*;

/// The annotations a worker gives the checkpoint layer it pushes.
fn pushed_layer(keys: &CheckpointKeys) -> anyhow::Result<Annotations> {
    let mut layer = checkpoint_layer(b"process memory".to_vec(), "trogon-chk-test");
    CheckpointFormat::WritableLayer.annotate(&mut layer.annotations);
    keys.seal(layer.data, &mut layer.annotations)?;
    Ok(layer.annotations)
}

#[test]
fn a_sealed_checkpoint_is_grouped_under_the_key_that_sealed_it() -> anyhow::Result<()> {
    let key = CheckpointKey::from_bytes(Zeroizing::new([1; 32]));
    let id = key.id().to_owned();
    let keys = CheckpointKeys::new(Some(key), vec![], AllowPlaintext)?;
    assert_eq!(
        checkpoint_seal(&[pushed_layer(&keys)?]),
        Some(CheckpointSeal::Sealed {
            algorithm: "hkdf-sha256-aes-256-gcm-v1".to_owned(),
            key_id: Some(id),
        })
    );
    Ok(())
}

#[test]
fn a_checkpoint_pushed_without_a_key_is_unencrypted() -> anyhow::Result<()> {
    let keys = CheckpointKeys::new(None, vec![], AllowPlaintext)?;
    assert_eq!(
        checkpoint_seal(&[pushed_layer(&keys)?]),
        Some(CheckpointSeal::Unencrypted)
    );
    Ok(())
}

#[test]
fn an_artifact_without_a_checkpoint_layer_is_not_a_checkpoint() {
    let rootfs_layer = BTreeMap::from([("org.opencontainers.image.title".to_owned(), "rootfs".to_owned())]);
    assert_eq!(checkpoint_seal(&[rootfs_layer]), None);
    assert_eq!(checkpoint_seal(&[]), None);
}

#[test]
fn the_checkpoint_layer_is_found_among_other_layers() {
    let checkpoint = BTreeMap::from([
        (CHECKPOINT_LAYER_ANNOTATION.to_owned(), "true".to_owned()),
        (
            ENCRYPTION_ANNOTATION.to_owned(),
            "hkdf-sha256-aes-256-gcm-v1".to_owned(),
        ),
    ]);
    assert_eq!(
        checkpoint_seal(&[BTreeMap::new(), checkpoint]),
        Some(CheckpointSeal::Sealed {
            algorithm: "hkdf-sha256-aes-256-gcm-v1".to_owned(),
            key_id: None,
        })
    );
}
