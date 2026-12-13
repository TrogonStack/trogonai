//! Descriptor counts the search gate charges.

use trogonai_harness_workspace::COLLECTION_CAP;

/// Descriptors left for everything else the process holds: sockets, pipes,
/// the journal, a store's open files.
pub(super) const DESCRIPTORS_KEPT_FREE: u64 = 64;

/// Descriptors a walk that keeps no file open is counted as holding. Measured
/// over a real repository, one grep peaked at 12 descriptors in the process
/// and eight side by side at 37, so a soft limit of 256 still admits a full
/// read group of eight.
pub(super) const DESCRIPTORS_PER_WALK: u32 = 16;

/// Descriptors a grep that keeps its matched files open is counted as
/// holding: its walk plus one per kept match's file, and it keeps at most
/// [`COLLECTION_CAP`] matches (#2561).
pub(super) const DESCRIPTORS_PER_KEEPING_GREP: u32 = DESCRIPTORS_PER_WALK + COLLECTION_CAP as u32;

/// The most descriptors the gate hands out however high the ceiling: enough
/// for the largest read group a tool may declare, 64 walks.
pub(super) const MOST_DESCRIPTORS: u64 = 64 * DESCRIPTORS_PER_KEEPING_GREP as u64;

/// The soft limit the gate raises the process to when the hard limit allows:
/// room for several greps that keep their files open side by side. macOS
/// refuses a soft limit above `OPEN_MAX`, which is this.
pub(super) const WANTED_SOFT_LIMIT: u64 = 10_240;
