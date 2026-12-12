use super::{Attributes, Mapping, descriptor_trace::DescriptorTrace, fetch_context::FetchContext};

struct Entry {
    context: FetchContext,
    physical_page: u64,
    attributes: Attributes,
    trace: DescriptorTrace,
}

#[derive(Default)]
pub(crate) struct InstructionTranslationMemo {
    entry: Option<Entry>,
}

impl InstructionTranslationMemo {
    pub(super) fn lookup(&self, context: &FetchContext, ram: &[u8], address: u64) -> Option<Mapping> {
        let entry = self.entry.as_ref()?;
        if entry.context != *context {
            return None;
        }
        if !entry.trace.matches(ram) {
            return None;
        }
        Some(Mapping {
            address: entry.physical_page | (address & 4095),
            attributes: entry.attributes,
        })
    }

    pub(super) fn insert(&mut self, context: FetchContext, mapping: Mapping, trace: DescriptorTrace) {
        self.entry = trace.cacheable().then_some(Entry {
            context,
            physical_page: mapping.address & !4095,
            attributes: mapping.attributes,
            trace,
        });
    }
}
