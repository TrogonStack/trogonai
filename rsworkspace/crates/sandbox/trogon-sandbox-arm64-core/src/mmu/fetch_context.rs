use crate::{Machine, processor_mode::Mode};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FetchContext {
    virtual_page: u64,
    ttbr: [u64; 2],
    tcr: u64,
    mair: u64,
    sctlr: u64,
    mode: Mode,
    pan: bool,
    ram_base: u64,
    ram_address: usize,
    ram_bytes: usize,
}

impl FetchContext {
    pub(super) fn new(machine: &Machine, address: u64, bytes: usize, mode: Mode) -> Option<Self> {
        if bytes != 4 || address & 3 != 0 || machine.cpu.sctlr & 1 == 0 {
            return None;
        }
        Some(Self {
            virtual_page: address & !4095,
            ttbr: machine.cpu.translation.ttbr,
            tcr: machine.cpu.translation.tcr,
            mair: machine.cpu.translation.mair,
            sctlr: machine.cpu.sctlr,
            mode,
            pan: machine.cpu.pan,
            ram_base: machine.base,
            ram_address: machine.ram.as_ptr() as usize,
            ram_bytes: machine.ram.len(),
        })
    }
}
