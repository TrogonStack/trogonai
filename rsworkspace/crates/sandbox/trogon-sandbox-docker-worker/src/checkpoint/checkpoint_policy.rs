/// Whether a worker restores checkpoints that were pushed unencrypted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CheckpointPolicy {
    /// Restore unencrypted checkpoints, such as ones pushed before a key was set.
    #[default]
    AllowPlaintext,
    /// Refuse unencrypted checkpoints. Needs a key to encrypt new ones.
    RequireEncrypted,
}
