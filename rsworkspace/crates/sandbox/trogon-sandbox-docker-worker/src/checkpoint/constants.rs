pub const CHECKPOINT_LAYER_ANNOTATION: &str = "trogon.docker.checkpoint.v1";
pub const CHECKPOINT_NAME_ANNOTATION: &str = "trogon.docker.checkpoint.name";

/// Directory inside a checkpoint archive that holds the CRIU process files.
pub(crate) const PROCESS_DIR: &str = "process";
/// Layer annotation naming the checkpoint archive format.
pub(crate) const FORMAT_ANNOTATION: &str = "trogon.docker.checkpoint.format";
pub(crate) const WRITABLE_LAYER_FORMAT: &str = "writable-layer-v2";
/// Archive member describing a writable-layer checkpoint's filesystem.
pub(crate) const FILESYSTEM_METADATA: &str = "filesystem.json";
/// Names the original image a rebuilt checkpoint image extends.
pub(crate) const CHECKPOINT_PARENT_LABEL: &str = "sandbox.trogon.live/checkpoint-parent";
/// Repository of the temporary tags that keep rebuilt checkpoint images alive.
pub(crate) const TEMPORARY_REPOSITORY: &str = "trogon-sandbox-live";
/// What Podman's Docker API puts before a name that was tagged without a registry.
pub(crate) const DOCKER_HUB_LIBRARY_PREFIX: &str = "docker.io/library/";
/// Layer annotation naming the cipher a checkpoint archive is sealed with.
pub(crate) const ENCRYPTION_ANNOTATION: &str = "trogon.docker.checkpoint.encryption";
/// Layer annotation naming the key a sealed checkpoint archive needs.
pub(crate) const KEY_ID_ANNOTATION: &str = "trogon.docker.checkpoint.key-id";
/// HKDF-SHA256 derives a fresh AES-256-GCM key for each archive from the configured key.
pub(crate) const ENCRYPTION_ALGORITHM: &str = "hkdf-sha256-aes-256-gcm-v1";
/// Separates checkpoint archive keys from any other use of the same key material.
pub(crate) const KEY_DERIVATION_INFO: &[u8] = b"trogon.docker.checkpoint archive key v1";
pub(crate) const KEY_LEN: usize = 32;
pub(crate) const SALT_LEN: usize = 32;
pub(crate) const NONCE_LEN: usize = 12;
/// Hex digits of the key fingerprint used as its id.
pub(crate) const KEY_ID_LEN: usize = 16;
/// Manifests the checkpoint key inventory reads from a registry at once.
pub(crate) const MANIFEST_READS_IN_FLIGHT: usize = 8;
