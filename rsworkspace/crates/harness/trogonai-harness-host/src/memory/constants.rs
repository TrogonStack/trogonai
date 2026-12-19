use crate::private_state::LeafName;

/// The one device an in-memory filesystem has.
///
/// Not zero, so that a test asserting on a device number cannot pass against a
/// value some other code left unset.
pub(super) const MEMORY_DEVICE: u64 = 1;

/// How many links a single resolution may be chased through.
///
/// A map can hold a cycle just as a disk can, and a double that spun on one
/// would hang the test rather than fail it.
pub(super) const MAX_LINK_HOPS: usize = 40;

/// The lock file that serializes private-file mutations in one directory.
pub(super) const MUTATION_LOCK: LeafName = LeafName::from_static(".trogonai-private-mutation.lock");

/// How the link walk spells a step up, so it can be applied where the walk has reached.
pub(super) const PARENT_NAME: &str = "..";

/// How the link walk spells "what has been reached must be a directory".
///
/// [`std::path::Component`] never reports it inside a name, so no path or link
/// target can put one on the walk.
pub(super) const DIRECTORY_CHECK: &str = ".";
