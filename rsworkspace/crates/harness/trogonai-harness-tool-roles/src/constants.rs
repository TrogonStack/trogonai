//! Limits, timeouts and import prefixes shared across the crate.

use std::time::Duration;

/// The most bytes of one output stream a role-run process keeps.
pub const MAX_CAPTURE_BYTES: usize = 1024 * 1024;

/// How often a running guest reaches an epoch check while a ticker runs.
pub const EPOCH_TICK: Duration = Duration::from_millis(10);

/// The message of the trap an [`Interruption`] raises inside the guest.
pub const INTERRUPTED: &str = "the host interrupted the guest";

/// Interface-name prefixes no trogonai component may import, however it reaches them.
///
/// The guests own no filesystem: workspace access goes through the host's
/// `workspace` interface, which admits every path. A component that imports
/// `wasi:filesystem` would bypass that admission, so the host refuses it.
pub const FORBIDDEN_IMPORTS: [&str; 1] = ["wasi:filesystem/"];

/// How many memories, tables, and component instances each tool-role engine
/// pools, and so how many single-memory calls one engine runs at once;
/// calls past this wait for a slot to free.
pub(crate) const POOL_SLOTS: u32 = 256;

/// Fiber stacks pooled per slot. A guest's concurrent tasks each run on their
/// own stack, so a call can hold more than one; the pool's stacks cost about
/// 8 GiB of address space, against its memories' 1 TiB.
pub(crate) const STACKS_PER_POOL_SLOT: u32 = 16;

/// How many instance pools one process holds at once; an engine built past
/// this allocates on demand.
///
/// Wasmtime protects a guard page below every pooled fiber stack, which
/// splits the stacks' mapping in two per stack: about 8,192 mappings per pool.
/// A process that runs out of mappings can no longer start a thread,
/// grow its heap, or run a guest, so the pools take at most about half of them.
pub(crate) const MAX_INSTANCE_POOLS: usize = 4;

/// Linux's default `vm.max_map_count`, the most mappings one process may hold.
const DEFAULT_MAX_MAP_COUNT: usize = 65_530;

const MAPPINGS_PER_POOLED_STACK: usize = 2;

/// What the pools leave for threads, the heap, compiled code, and guests on
/// the on-demand allocator.
const MAPPINGS_LEFT_BY_POOLS: usize = 32_000;

const _: () = assert!(
    MAX_INSTANCE_POOLS * (POOL_SLOTS * STACKS_PER_POOL_SLOT) as usize * MAPPINGS_PER_POOLED_STACK
        + MAPPINGS_LEFT_BY_POOLS
        <= DEFAULT_MAX_MAP_COUNT,
    "the instance pools would take the process to its mapping limit"
);
