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
