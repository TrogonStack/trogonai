#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the adapter modules implement one provider across many files and reach each other through its impl blocks"
    )
)]
#![recursion_limit = "256"]
#![cfg_attr(test, allow(clippy::disallowed_methods, reason = "tests drive the daemon directly"))]

mod checkpoint;
mod file_ops;
mod fresh_id;
mod hardening_overrides;
mod launch_guard;
mod port_forward;
mod profile;
#[cfg(test)]
mod stalled_daemon;
#[cfg(test)]
mod support_tests;
mod telemetry;

pub mod adapter;
pub mod browser;
pub mod digest_cache;
pub mod heartbeat;
pub mod nats_lifecycle;
pub mod owner_store;
pub mod registry_auth;
pub mod rollback_state;
pub mod snapshot;
pub mod terminal;
pub mod vault_binding_args;
pub mod warm_pool;
pub mod worker;
#[cfg(unix)]
pub mod workspace_slots;

pub use checkpoint::checkpoint_key::CheckpointKey;
pub use checkpoint::checkpoint_key_error::CheckpointKeyError;
pub use checkpoint::checkpoint_policy::CheckpointPolicy;
pub use checkpoint::encryption::CheckpointKeys;
pub use checkpoint::key_inventory::{CheckpointKeyInventory, CheckpointSeal, checkpoint_key_inventory};
pub use checkpoint::{
    CHECKPOINT_LAYER_ANNOTATION, CHECKPOINT_NAME_ANNOTATION, checkpoint_layer, checkpoint_name_from_annotations,
    checkpoint_storage_dir, gzip_checkpoint, is_checkpoint_layer, tar_checkpoint_dir, untar_checkpoint,
};

pub use profile::{PROFILE, profile_with_resources, resources};
pub use warm_pool::{WarmContainer, WarmPool, WarmPoolConfig};
