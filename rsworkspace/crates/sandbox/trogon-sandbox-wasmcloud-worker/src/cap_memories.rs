use wasm_encoder::reencode::{Error, Reencode, ReencodeComponent};

use crate::MemoryCapRejectionError;

/// Caps every 32-bit, non-shared linear memory, defined or imported, of every embedded core module
/// at `budget_pages`. Each memory gets the whole budget.
pub(crate) struct CapMemories {
    pub(crate) budget_pages: u64,
    pub(crate) seen: usize,
    pub(crate) capped: usize,
}

impl Reencode for CapMemories {
    type Error = MemoryCapRejectionError;

    fn memory_type(
        &mut self,
        ty: wasmparser::MemoryType,
    ) -> Result<wasm_encoder::MemoryType, Error<MemoryCapRejectionError>> {
        if ty.memory64 {
            return Err(Error::UserError(MemoryCapRejectionError::Memory64));
        }
        if ty.shared {
            return Err(Error::UserError(MemoryCapRejectionError::Shared));
        }
        let mut out = wasm_encoder::reencode::utils::memory_type(self, ty);
        self.seen += 1;
        let new_max = out.maximum.map_or(self.budget_pages, |m| m.min(self.budget_pages));
        if out.minimum > new_max {
            return Err(Error::UserError(MemoryCapRejectionError::MinimumExceedsBudget {
                minimum: out.minimum,
                budget: self.budget_pages,
            }));
        }
        if out.maximum != Some(new_max) {
            self.capped += 1;
        }
        out.maximum = Some(new_max);
        Ok(out)
    }
}

impl ReencodeComponent for CapMemories {}
