use crate::{Access, comparator::Comparator, processor_mode::Mode};

#[derive(Default)]
pub(crate) struct DebugRegisters {
    pub monitor: u32,
    pub breakpoints: [Comparator; 2],
    pub watchpoints: [Comparator; 2],
}

impl DebugRegisters {
    pub fn active(&self, daif: u8, mode: Mode) -> bool {
        self.monitor & (1 << 15) != 0 && (mode.is_user() || (self.monitor & (1 << 13) != 0 && daif & 8 == 0))
    }

    fn context_link(&self, control: u32, context: u32, mode: Mode) -> bool {
        let index = ((control >> 16) & 15) as usize;
        index == 1
            && self.breakpoints[index].enabled_at(mode)
            && ((self.breakpoints[index].control >> 20) & 15) == 3
            && self.breakpoints[index].value as u32 == context
    }

    pub fn at_instruction(&self, pc: u64, context: u32, mode: Mode) -> bool {
        self.breakpoints.iter().enumerate().any(|(index, comparator)| {
            let kind = (comparator.control >> 20) & 15;
            comparator.enabled_at(mode)
                && match kind {
                    0 | 1 => {
                        comparator.value & !3 == pc
                            && (kind == 0 || self.context_link(comparator.control, context, mode))
                    }
                    2 => index == 1 && comparator.value as u32 == context,
                    _ => false,
                }
        })
    }

    pub fn at_data(&self, address: u64, bytes: usize, access: Access, context: u32, mode: Mode) -> bool {
        let direction = if access == Access::Write { 1 << 4 } else { 1 << 3 };
        self.watchpoints.iter().any(|watch| {
            if !watch.enabled_at(mode)
                || watch.control & direction == 0
                || (watch.control & (1 << 20) != 0 && !self.context_link(watch.control, context, mode))
            {
                return false;
            }
            let address_mask = (watch.control >> 24) & 31;
            if address_mask >= 3 {
                let base = watch.value & (u64::MAX << address_mask);
                let last = base | ((1u64 << address_mask) - 1);
                return address <= last && base <= address.saturating_add(bytes as u64 - 1);
            }
            let base = watch.value & !7;
            let selected = (watch.control >> 5) & 255;
            (0..bytes).any(|i| {
                let offset = address.wrapping_add(i as u64).wrapping_sub(base);
                offset < 8 && selected & (1 << offset) != 0
            })
        })
    }
}
