use durable_nats_sdk::protection::ProtectedCodec;

#[cfg(not(unix))]
pub fn load(_: &str, _: &str) -> Option<ProtectedCodec> {
    None
}

#[cfg(unix)]
pub fn load(path: &str, origin: &str) -> Option<ProtectedCodec> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use durable_nats_sdk::{KeyAlias, KeyEntry, OriginProtection, PayloadProtection};
    use serde::Deserialize;
    use std::{collections::BTreeMap, fs, os::unix::fs::MetadataExt};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Config {
        version: u32,
        origin: String,
        current: String,
        keys: BTreeMap<String, Entry>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Entry {
        encryption_key: String,
        fingerprint_key: String,
        read_only: bool,
    }

    let before = fs::symlink_metadata(path).ok()?;
    if !before.is_file() {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file()
        || metadata.mode() & 0o077 != 0
        || metadata.dev() != before.dev()
        || metadata.ino() != before.ino()
    {
        return None;
    }
    let config: Config = serde_json::from_reader(file).ok()?;
    if config.version != 1 || origin.is_empty() || config.origin != origin {
        return None;
    }
    let mut keys = BTreeMap::new();
    for (alias, entry) in config.keys {
        keys.insert(
            KeyAlias::parse(alias).ok()?,
            KeyEntry::new(
                URL_SAFE_NO_PAD.decode(entry.encryption_key).ok()?,
                URL_SAFE_NO_PAD.decode(entry.fingerprint_key).ok()?,
                entry.read_only,
            )
            .ok()?,
        );
    }
    let ring = OriginProtection::new(KeyAlias::parse(config.current).ok()?, keys).ok()?;
    ProtectedCodec::new(origin, &PayloadProtection::single(origin, ring)).ok()
}
