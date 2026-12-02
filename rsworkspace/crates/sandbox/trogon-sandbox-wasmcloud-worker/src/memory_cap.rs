use std::num::NonZeroU32;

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
        use wasm_encoder::reencode::ReencodeComponent;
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
mod tests {
    use super::*;
    use crate::MemoryCapRejection;

    fn guest(memory_wat: &str) -> GuestAdmission {
        let wat = format!(
            r#"(component
  (core module $m {memory_wat})
  (core instance $i (instantiate $m))
  (instance $e)
  (export "wasi:cli/run@0.3.0" (instance $e))
)"#
        );
        GuestAdmission::admit(wat::parse_str(wat).expect("wat")).expect("admitted")
    }

    fn max_of(bytes: &[u8]) -> Vec<Option<u64>> {
        let mut out = Vec::new();
        for payload in wasmparser::Parser::new(0).parse_all(bytes) {
            if let Ok(wasmparser::Payload::MemorySection(section)) = payload {
                for memory in section.into_iter().flatten() {
                    out.push(memory.maximum);
                }
            }
        }
        out
    }

    fn mib(n: u32) -> MemoryCap {
        MemoryCap::from_mib(NonZeroU32::new(n).expect("nonzero"))
    }

    #[test]
    fn refuses_two_memories_in_one_module() {
        assert!(mib(64).apply(&guest("(memory 1) (memory 1)")).is_err());
    }

    #[test]
    fn refuses_two_instances_of_the_same_memory_module() {
        let bytes = wat::parse_str(
            r#"(component
            (core module $m (memory 1))
            (core instance (instantiate $m))
            (core instance (instantiate $m))
            (instance $e)
            (export "wasi:cli/run@0.3.0" (instance $e))
        )"#,
        )
        .expect("wat");
        let guest = GuestAdmission::admit(bytes).expect("guest component");
        assert!(mib(64).apply(&guest).is_err());
    }

    #[test]
    fn refuses_a_second_instance_that_imports_the_first_instances_memory() {
        let bytes = wat::parse_str(
            r#"(component
            (core module $source (memory (export "memory") 1))
            (core module $consumer (import "from" "memory" (memory 1)))
            (core instance $m (instantiate $source))
            (core instance (instantiate $consumer (with "from" (instance $m))))
            (instance $e)
            (export "wasi:cli/run@0.3.0" (instance $e))
        )"#,
        )
        .expect("wat");
        let guest = GuestAdmission::admit(bytes).expect("guest component");
        assert!(matches!(
            mib(64).apply(&guest),
            Err(MemoryCapError::Rejected(MemoryCapRejection::MultipleMemories))
        ));
    }

    #[test]
    fn counts_a_nested_memory_again_if_its_component_is_instantiated_twice() {
        let bytes = wat::parse_str(
            r#"(component
            (component $child
              (core module $m (memory 1))
              (core instance (instantiate $m)))
            (instance (instantiate $child))
            (instance (instantiate $child))
            (instance $e)
            (export "wasi:cli/run@0.3.0" (instance $e))
        )"#,
        )
        .expect("wat");
        let guest = GuestAdmission::admit(bytes).expect("guest component");
        assert!(matches!(
            mib(64).apply(&guest),
            Err(MemoryCapError::Rejected(MemoryCapRejection::MultipleMemories))
        ));
    }

    #[test]
    fn converts_mib_to_pages() {
        assert_eq!(mib(64).budget_pages(), 1024);
        assert_eq!(mib(1).budget_pages(), 16);
    }

    #[test]
    fn clamps_to_the_32_bit_limit() {
        assert_eq!(mib(8192).budget_pages(), 65_536);
    }

    #[test]
    fn adds_a_maximum_to_an_unbounded_memory() {
        let capped = mib(64).apply(&guest("(memory 1)")).expect("capped");
        assert_eq!(max_of(capped.bytes()), vec![Some(1024)]);
        assert_eq!(capped.memories_seen(), 1);
        assert_eq!(capped.memories_capped(), 1);
    }

    #[test]
    fn lowers_a_larger_maximum() {
        let capped = mib(64).apply(&guest("(memory 1 60000)")).expect("capped");
        assert_eq!(max_of(capped.bytes()), vec![Some(1024)]);
        assert_eq!(capped.memories_capped(), 1);
    }

    #[test]
    fn keeps_a_smaller_maximum() {
        let capped = mib(64).apply(&guest("(memory 1 8)")).expect("capped");
        assert_eq!(max_of(capped.bytes()), vec![Some(8)]);
        assert_eq!(capped.memories_seen(), 1);
        assert_eq!(capped.memories_capped(), 0);
    }

    #[test]
    fn a_guest_without_memory_passes_through() {
        let capped = mib(64).apply(&guest("")).expect("capped");
        assert_eq!(capped.memories_seen(), 0);
    }

    #[test]
    fn the_capped_guest_is_a_valid_component() {
        let capped = mib(64).apply(&guest("(memory 1)")).expect("capped");
        wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
            .validate_all(capped.bytes())
            .expect("valid");
    }

    #[test]
    fn refuses_a_minimum_over_the_budget() {
        let err = mib(1).apply(&guest("(memory 17)")).expect_err("refused");
        assert!(matches!(
            err,
            MemoryCapError::Reencode(wasm_encoder::reencode::Error::UserError(
                MemoryCapRejection::MinimumExceedsBudget {
                    minimum: 17,
                    budget: 16
                }
            ))
        ));
    }

    #[test]
    fn refuses_shared_memory() {
        let err = mib(64).apply(&guest("(memory 1 2 shared)")).expect_err("refused");
        assert!(matches!(
            err,
            MemoryCapError::Reencode(wasm_encoder::reencode::Error::UserError(MemoryCapRejection::Shared))
        ));
    }

    #[test]
    fn refuses_memory64() {
        let err = mib(64).apply(&guest("(memory i64 1)")).expect_err("refused");
        assert!(matches!(
            err,
            MemoryCapError::Reencode(wasm_encoder::reencode::Error::UserError(MemoryCapRejection::Memory64))
        ));
    }
}
