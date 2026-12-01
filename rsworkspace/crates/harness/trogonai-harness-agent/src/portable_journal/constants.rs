pub(crate) const PLAIN_VERSION: u64 = 1;

pub(crate) const RESULT_VERSION: u64 = 2;

pub(crate) const USAGE_VERSION: u64 = 3;

pub(crate) const EXTERNAL_VERSION: u64 = 4;

pub(crate) const SUBSCRIPTION_VERSION: u64 = 5;

pub(crate) const PROJECTION_COMBINED_VERSION: u64 = 6;

/// Code-mode replay events. Events never reached version 6 before, and both
/// writer offsets are fixed, so its encodings (6, 12, 18) collide with none
/// an earlier writer produced.
pub(crate) const SCRIPT_VERSION: u64 = 6;

// A new writer fences every representation while retaining its shape class.
pub(crate) const LEGACY_WRITER_EPOCH_OFFSET: u64 = PROJECTION_COMBINED_VERSION;

pub(crate) const WRITER_EPOCH_OFFSET: u64 = 2 * PROJECTION_COMBINED_VERSION;

/// A record whose history turns live in content-addressed blobs is encoded in
/// a fourth band above every writer epoch: `REFERENCE_OFFSET + semantic`. A
/// reader that predates it finds no epoch the version fits and refuses it as
/// unsupported, rather than misreading a blob reference as a turn.
pub(crate) const REFERENCE_OFFSET: u64 = 18;

// Each band is one semantic range wide and the bands are written down, not
// derived: a new semantic version that widened the range would make two bands
// overlap and an encoding name two versions, so it must not compile silently.
const _: () = assert!(SCRIPT_VERSION <= PROJECTION_COMBINED_VERSION);

const _: () = assert!(REFERENCE_OFFSET == WRITER_EPOCH_OFFSET + PROJECTION_COMBINED_VERSION);

/// The most answers one run keeps. Above the program's call and lookup
/// budgets together, so a run within its budgets is always fully recorded.
pub const MAX_SCRIPT_ANSWERS: usize = 64;
