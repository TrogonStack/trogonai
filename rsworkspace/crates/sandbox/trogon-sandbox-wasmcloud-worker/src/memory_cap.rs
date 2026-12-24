use std::num::NonZeroU32;

use wasm_encoder::reencode::ReencodeComponent;

use crate::cap_memories::CapMemories;
use crate::constants::{MAX_WASM32_PAGES, WASM_PAGE_BYTES};
use crate::{CappedGuest, GuestAdmission, MemoryCapError};

/// A memory budget, applied by rewriting the guest.
///
/// Cosmonic Desktop accepts `memoryLimitMb` but does not enforce it, so the worker lowers the
/// declared maximum of every guest linear memory to the budget before composing. A guest that grows
/// past it gets `memory.grow = -1`. Only the guest is capped; the runner and stdio memories are ours
/// and bounded by design. Admission allows one linear memory across core instances. Tables have
/// no configured cap. Memory64, shared memory and minimums beyond the budget are refused.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct MemoryCap {
    budget_pages: u64,
}

impl MemoryCap {
    /// A budget of `memory_mib` MiB, clamped to what a 32-bit memory can address.
    pub fn from_mib(memory_mib: NonZeroU32) -> Self {
        let pages = u64::from(memory_mib.get()) * 1024 * 1024 / WASM_PAGE_BYTES;
        Self {
            budget_pages: pages.clamp(1, MAX_WASM32_PAGES),
        }
    }

    /// The budget, in 64 KiB pages.
    pub fn budget_pages(&self) -> u64 {
        self.budget_pages
    }

    /// Rewrites the guest so no memory can grow past the budget.
    pub fn apply(&self, guest: &GuestAdmission) -> Result<CappedGuest, MemoryCapError> {
        let mut cap = CapMemories {
            budget_pages: self.budget_pages,
            seen: 0,
            capped: 0,
        };
        let mut component = wasm_encoder::Component::new();
        cap.parse_component(&mut component, wasmparser::Parser::new(0), guest.bytes())
            .map_err(MemoryCapError::Reencode)?;
        crate::memory_instances::check(guest.bytes())?;
        Ok(CappedGuest {
            bytes: component.finish(),
            memories_seen: cap.seen,
            memories_capped: cap.capped,
            budget_pages: self.budget_pages,
        })
    }
}

#[cfg(test)]
mod tests;
