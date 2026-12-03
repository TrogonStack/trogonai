mod attributes;
mod descriptor;
mod descriptor_trace;
mod fetch_context;
mod instruction_translation_memo;
use descriptor_trace::DescriptorTrace;
use fetch_context::FetchContext;
pub(crate) use instruction_translation_memo::InstructionTranslationMemo;
#[cfg(test)]
mod instruction_fetch_tests;

use crate::{Fault, Machine, privilege::Mode};
use attributes::Attributes;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum DataAlignment {
    Byte = 1,
    Halfword = 2,
    Word = 4,
    Doubleword = 8,
    Quadword = 16,
}

impl DataAlignment {
    fn scalar(bytes: usize) -> Option<Self> {
        match bytes {
            1 => Some(Self::Byte),
            2 => Some(Self::Halfword),
            4 => Some(Self::Word),
            8 => Some(Self::Doubleword),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DataKind {
    Ordinary,
    Simd,
    Structure,
    Ordered,
    Exclusive,
    Atomic,
    CacheZero,
}

impl DataKind {
    fn requires_natural_alignment(self) -> bool {
        matches!(self, Self::Ordered | Self::Exclusive | Self::Atomic)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DataAccess {
    address: u64,
    alignment: DataAlignment,
    access: Access,
    mode: Mode,
    kind: DataKind,
}

impl DataAccess {
    pub fn read(address: u64, bytes: usize, mode: Mode, kind: DataKind) -> Result<Self, Fault> {
        Self::new(address, bytes, Access::Read, mode, kind)
    }

    pub fn write(address: u64, bytes: usize, mode: Mode, kind: DataKind) -> Result<Self, Fault> {
        Self::new(address, bytes, Access::Write, mode, kind)
    }

    fn new(address: u64, bytes: usize, access: Access, mode: Mode, kind: DataKind) -> Result<Self, Fault> {
        let alignment = if bytes == 16 {
            Some(DataAlignment::Quadword)
        } else {
            DataAlignment::scalar(bytes)
        }
        .ok_or(Fault::Address(address))?;
        Ok(Self {
            address,
            alignment,
            access,
            mode,
            kind,
        })
    }

    fn aligned(self) -> bool {
        self.address & (self.alignment as u64 - 1) == 0
    }

    fn fault(self, address: u64) -> Fault {
        Fault::Translation {
            address,
            access: self.access,
            fsc: 0x21,
        }
    }

    fn chunk_bytes(self) -> usize {
        let width = (self.alignment as usize).min(8);
        if self.address & (width as u64 - 1) == 0 {
            width
        } else {
            1
        }
    }
}

#[derive(Clone, Copy)]
struct DataSubaccess {
    operation: DataAccess,
    address: u64,
    bytes: usize,
}

#[derive(Clone, Copy)]
enum TranslationKind {
    Data(DataAccess),
    Instruction,
    Probe,
}

impl TranslationKind {
    fn check_memory_type(self, attributes: Attributes, address: u64) -> Result<(), Fault> {
        if let Self::Data(operation) = self
            && attributes.is_device()
            && (!operation.aligned() || matches!(operation.kind, DataKind::CacheZero))
        {
            return Err(operation.fault(address));
        }
        Ok(())
    }
}

struct TranslationRequest {
    address: u64,
    access: Access,
    mode: Mode,
    pan: bool,
    kind: TranslationKind,
}

#[derive(Default)]
pub(crate) struct Translation {
    pub ttbr: [u64; 2],
    pub tcr: u64,
    pub mair: u64,
    pub par: u64,
}

const PHYSICAL_MASK: u64 = (1 << 40) - 1;

#[derive(Clone, Copy)]
struct Mapping {
    address: u64,
    attributes: Attributes,
}

impl Machine {
    pub(crate) fn check_data_alignment(
        &self,
        address: u64,
        alignment: DataAlignment,
        access: Access,
    ) -> Result<(), Fault> {
        if self.cpu.sctlr & 2 != 0 && address & (alignment as u64 - 1) != 0 {
            return Err(Fault::Translation {
                address,
                access,
                fsc: 0x21,
            });
        }
        Ok(())
    }

    fn check_data_operation(&self, operation: DataAccess) -> Result<(), Fault> {
        if operation.kind.requires_natural_alignment() && !operation.aligned() {
            return Err(operation.fault(operation.address));
        }
        self.check_data_alignment(operation.address, operation.alignment, operation.access)
    }

    pub(crate) fn physical_data(&self, operation: DataAccess) -> Result<u64, Fault> {
        self.check_data_operation(operation)?;
        self.translate(TranslationRequest {
            address: operation.address,
            access: operation.access,
            mode: operation.mode,
            pan: self.cpu.pan,
            kind: TranslationKind::Data(operation),
        })
        .map(|mapping| mapping.address)
    }

    fn data_subaccess(&self, subaccess: DataSubaccess) -> Result<u64, Fault> {
        let operation = subaccess.operation;
        let mapping = self.translate(TranslationRequest {
            address: subaccess.address,
            access: operation.access,
            mode: operation.mode,
            pan: self.cpu.pan,
            kind: TranslationKind::Data(operation),
        })?;
        self.observe_data(subaccess.address, subaccess.bytes, operation.access)?;
        Ok(mapping.address)
    }

    pub(crate) fn address_translate(&mut self, op: u32) -> Result<(), Fault> {
        let access = if op & 32 == 0 { Access::Read } else { Access::Write };
        let user = op & 64 != 0;
        let address = self.cpu.read((op & 31) as usize, false);
        self.cpu.translation.par = match self.translate(TranslationRequest {
            address,
            access,
            mode: if user { Mode::User } else { self.cpu.mode },
            pan: false,
            kind: TranslationKind::Probe,
        }) {
            Ok(mapping) => (mapping.address & !4095) | mapping.attributes.par() | 0xa00,
            Err(Fault::Translation { fsc, .. }) => (u64::from(fsc) << 1) | 0x801,
            Err(other) => return Err(other),
        };
        Ok(())
    }

    fn translate(&self, request: TranslationRequest) -> Result<Mapping, Fault> {
        self.translate_recording(request, None)
    }

    fn translate_recording(
        &self,
        request: TranslationRequest,
        mut trace: Option<&mut DescriptorTrace>,
    ) -> Result<Mapping, Fault> {
        #[cfg(test)]
        if matches!(request.kind, TranslationKind::Instruction) {
            crate::telemetry::instruction_translation::record_walk();
        }
        let TranslationRequest {
            address: original,
            access,
            mode,
            pan,
            kind,
        } = request;
        let user = mode.is_user();
        if self.cpu.sctlr & 1 == 0 {
            if original > PHYSICAL_MASK {
                return Err(Fault::Translation {
                    address: original,
                    access,
                    fsc: 0,
                });
            }
            let attributes = if matches!(kind, TranslationKind::Instruction) {
                Attributes::instruction_default(self.cpu.sctlr & (1 << 12) != 0)
            } else {
                Attributes::device()
            };
            kind.check_memory_type(attributes, original)?;
            return Ok(Mapping {
                address: original,
                attributes,
            });
        }
        // Bit 55 selects the translation regime even when the top byte carries a tag.
        let upper = ((original >> 55) & 1) as usize;
        let tcr = self.cpu.translation.tcr;
        let va = if tcr & (1 << (37 + upper)) != 0 {
            if upper == 1 {
                original | 0xff00_0000_0000_0000
            } else {
                original & 0x00ff_ffff_ffff_ffff
            }
        } else {
            original
        };
        let fail = |fsc: u8| Fault::Translation {
            address: original,
            access,
            fsc,
        };
        let tsz = ((tcr >> (upper * 16)) & 63) as u32;
        if !(16..=39).contains(&tsz) {
            return Err(fail(0));
        }
        let va_bits = 64 - tsz;
        if va >> va_bits != if upper == 1 { u64::MAX >> va_bits } else { 0 } {
            return Err(fail(0));
        }
        let granule = match (upper, (tcr >> (if upper == 1 { 30 } else { 14 })) & 3) {
            (0, 0) | (1, 2) => 12u32,
            (0, 2) | (1, 1) => 14u32,
            _ => return Err(fail(0)),
        };
        let bits = granule - 3;
        let levels = (va_bits - granule).div_ceil(bits);
        let first = 4 - levels;
        let top_bits = va_bits - granule - bits * (levels - 1);
        let mut table = self.cpu.translation.ttbr[upper] & PHYSICAL_MASK & !((1u64 << (top_bits + 3)) - 1);
        if tcr & (1 << (7 + upper * 16)) != 0 {
            return Err(fail((4 + first) as u8));
        }
        let mut read_only = false;
        let mut allow_user = true;
        let mut no_execute = false;
        let mut user_no_execute = false;
        for level in first..4 {
            let shift = granule + bits * (3 - level);
            let index = (va >> shift) & ((1u64 << (if level == first { top_bits } else { bits })) - 1);
            let p = table + index * 8;
            let range = self.ram_range(p, 8).map_err(|_| fail((0x14 + level) as u8))?;
            let desc = u64::from_le_bytes(self.ram[range.clone()].try_into().map_err(|_| Fault::Address(p))?);
            if let Some(trace) = trace.as_deref_mut() {
                trace.record(range.start, desc);
            }
            if desc & 1 == 0 {
                return Err(fail((4 + level) as u8));
            }
            if level < 3 && desc & 2 != 0 {
                read_only |= desc & (1 << 62) != 0;
                allow_user &= desc & (1 << 61) == 0;
                no_execute |= desc & (1 << 59) != 0;
                user_no_execute |= desc & (1 << 60) != 0;
                table = desc & PHYSICAL_MASK & !((1u64 << granule) - 1);
                continue;
            }
            if (level == 3) != (desc & 2 != 0) || level == 0 {
                return Err(fail((4 + level) as u8));
            }
            if desc & (1 << 10) == 0 {
                return Err(fail((8 + level) as u8));
            }
            let attributes = Attributes::decode(self.cpu.translation.mair, desc);
            kind.check_memory_type(attributes, original)?;
            read_only |= desc & (1 << 7) != 0;
            allow_user &= desc & (1 << 6) != 0;
            no_execute |= desc & (1 << 53) != 0 || (!read_only && (allow_user || self.cpu.sctlr & (1 << 19) != 0));
            user_no_execute |= desc & (1 << 54) != 0 || (!read_only && self.cpu.sctlr & (1 << 19) != 0);
            if (user && !allow_user)
                || (access == Access::Write && read_only)
                || (access == Access::Execute && if user { user_no_execute } else { no_execute })
                || (!user && access != Access::Execute && pan && allow_user)
            {
                return Err(fail((12 + level) as u8));
            }
            let offset_mask = (1u64 << shift) - 1;
            return Ok(Mapping {
                address: (desc & PHYSICAL_MASK & !offset_mask) | (va & offset_mask),
                attributes: attributes.effective(matches!(kind, TranslationKind::Instruction), self.cpu.sctlr),
            });
        }
        Err(fail(7))
    }

    pub(crate) fn read_virtual(&mut self, addr: u64, count: usize, access: Access) -> Result<u64, Fault> {
        self.read_virtual_as(addr, count, access, self.cpu.mode)
    }

    pub(crate) fn read_virtual_as(
        &mut self,
        addr: u64,
        count: usize,
        access: Access,
        mode: Mode,
    ) -> Result<u64, Fault> {
        DataAlignment::scalar(count).ok_or(Fault::Address(addr))?;
        if access == Access::Execute {
            let request = TranslationRequest {
                address: addr,
                access,
                mode,
                pan: self.cpu.pan,
                kind: TranslationKind::Instruction,
            };
            let Some(context) = FetchContext::new(self, addr, count, mode) else {
                let mapping = self.translate(request)?;
                return self.physical_read(mapping.address, count);
            };
            if let Some(mapping) = self.instruction_memo.lookup(&context, &self.ram, addr) {
                return self.physical_read(mapping.address, count);
            }
            let mut trace = DescriptorTrace::default();
            let mapping = self.translate_recording(request, Some(&mut trace))?;
            let value = self.physical_read(mapping.address, count)?;
            self.instruction_memo.insert(context, mapping, trace);
            return Ok(value);
        }
        let operation = DataAccess::new(addr, count, access, mode, DataKind::Ordinary)?;
        self.read_data(operation).map(|value| value as u64)
    }

    pub(crate) fn read_data(&mut self, operation: DataAccess) -> Result<u128, Fault> {
        self.check_data_operation(operation)?;
        let count = operation.alignment as usize;
        let chunk = operation.chunk_bytes();
        let mut value = 0_u128;
        for offset in (0..count).step_by(chunk) {
            let subaccess = DataSubaccess {
                operation,
                address: operation.address.wrapping_add(offset as u64),
                bytes: chunk,
            };
            let physical = self.data_subaccess(subaccess)?;
            value |= u128::from(self.physical_read(physical, chunk)?) << (8 * offset);
        }
        Ok(value)
    }

    pub(crate) fn write_data(&mut self, operation: DataAccess, value: u128) -> Result<(), Fault> {
        self.check_data_operation(operation)?;
        let count = operation.alignment as usize;
        let chunk = operation.chunk_bytes();
        for offset in (0..count).step_by(chunk) {
            let subaccess = DataSubaccess {
                operation,
                address: operation.address.wrapping_add(offset as u64),
                bytes: chunk,
            };
            let physical = self.data_subaccess(subaccess)?;
            self.physical_write(physical, chunk, (value >> (8 * offset)) as u64)?;
        }
        Ok(())
    }

    pub fn load(&mut self, addr: u64, count: usize) -> Result<u64, Fault> {
        self.read_virtual(addr, count, Access::Read)
    }

    pub fn store(&mut self, addr: u64, count: usize, value: u64) -> Result<(), Fault> {
        self.store_as(addr, count, value, self.cpu.mode)
    }

    pub(crate) fn store_as(&mut self, addr: u64, count: usize, value: u64, mode: Mode) -> Result<(), Fault> {
        DataAlignment::scalar(count).ok_or(Fault::Address(addr))?;
        self.write_data(
            DataAccess::write(addr, count, mode, DataKind::Ordinary)?,
            u128::from(value),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::Cpu;

    fn test_machine() -> Machine {
        Machine {
            cpu: Cpu::default(),
            base: 0,
            ram: vec![0; 1 << 20],
            instruction_memo: Default::default(),
            input: Default::default(),
            output: Vec::new(),
            disk: None,
            block: Default::default(),
            net: Default::default(),
            gpu: None,
            gic: Default::default(),
            uart: Default::default(),
        }
    }

    #[test]
    fn page_tables_translate_reads_writes_and_instruction_fetches() -> Result<(), Fault> {
        for (page_shift, tg) in [(12, 0), (14, 2)] {
            let mut machine = test_machine();
            let page = 1u64 << page_shift;
            let root = page;
            let middle = 2 * page;
            let leaf = 3 * page;
            let first = 4 * page;
            let second = 5 * page;
            machine.store(root, 8, middle | 3)?;
            machine.store(middle, 8, leaf | 3)?;
            machine.store(leaf, 8, first | 0x403)?;
            machine.store(leaf + 8, 8, second | 0x403)?;
            machine.store(first + 64, 4, 0xd503_201f)?;
            machine.cpu.translation.ttbr[0] = root;
            machine.cpu.translation.tcr = 25 | (tg << 14);
            machine.cpu.translation.mair = 0xff;
            machine.cpu.sctlr = 1;
            machine.cpu.pc = 64;
            machine.instruction()?;
            assert_eq!(machine.cpu.pc, 68);
            machine.store(page - 2, 4, 0x1234_5678)?;
            assert_eq!(machine.load(page - 2, 4)?, 0x1234_5678);
            assert_eq!(machine.physical_read(first + page - 2, 2)?, 0x5678);
            assert_eq!(machine.physical_read(second, 2)?, 0x1234);
            machine.physical_write(leaf, 8, first | 0x443)?;
            machine.cpu.pan = true;
            assert!(matches!(machine.load(0, 8), Err(Fault::Translation { fsc: 15, .. })));
            assert!(machine.store(0, 8, 10).is_err());
            assert!(matches!(
                machine.read_virtual(64, 4, Access::Execute),
                Err(Fault::Translation { fsc: 15, .. })
            ));
            machine.physical_write(leaf, 8, first | 0x4c3)?;
            assert_eq!(machine.read_virtual(64, 4, Access::Execute)?, 0xd503_201f);
            machine.cpu.mode = crate::privilege::Mode::User;
            assert!(machine.load(0, 8).is_ok());
            assert!(machine.store(0, 8, 10).is_err());
            machine.physical_write(leaf, 8, first | (1 << 54) | 0x4c3)?;
            assert!(machine.read_virtual(64, 4, Access::Execute).is_err());
            machine.cpu.mode = crate::privilege::Mode::KernelHandler;
            machine.physical_write(middle, 8, leaf | (1 << 61) | 3)?;
            assert!(machine.load(0, 8).is_ok());
            machine.cpu.pan = false;
            machine.physical_write(leaf, 8, first | 0x483)?;
            assert!(matches!(
                machine.store(0, 1, 1),
                Err(Fault::Translation {
                    fsc: 15,
                    access: Access::Write,
                    ..
                })
            ));
        }
        Ok(())
    }

    #[test]
    fn unprivileged_scalar_transfers_apply_user_page_permissions_at_el1() -> Result<(), Fault> {
        let mut m = test_machine();
        let code = 0x4000;
        let data = 0x8000;
        m.store(0x1000, 8, 0x2003)?;
        m.store(0x2000, 8, 0x3003)?;
        m.store(0x3000, 8, code | 0x403)?;
        m.store(0x3008, 8, data | 0x443)?;
        m.store(0x3010, 8, 0xa403)?;
        m.cpu.translation.ttbr[0] = 0x1000;
        m.cpu.translation.tcr = 25;
        m.cpu.translation.mair = 0xff;
        m.cpu.sctlr = 1;
        m.cpu.pan = true;
        m.cpu.regs[5] = 0x1010;
        m.cpu.regs[3] = 0xfedc_ba98_8000_ff82;
        for (bytes, disp, store, load) in [
            (1, 2, 0x381fe8a3, 0x385fe8a4),
            (2, 4, 0x781fc8a3, 0x785fc8a4),
            (4, 8, 0xb81f88a3, 0xb85f88a4),
            (8, 16, 0xf81f08a3, 0xf85f08a4),
        ] {
            m.cpu.pc = 0;
            m.physical_write(code, 4, store)?;
            m.physical_write(code + 4, 4, load)?;
            m.instruction()?;
            m.instruction()?;
            assert_eq!(m.cpu.pc, 8);
            let value = m.cpu.regs[3] & (u64::MAX >> (64 - bytes * 8));
            assert_eq!(m.physical_read(data + 16 - disp, bytes)?, value);
            assert_eq!(m.cpu.regs[4], value);
            assert_eq!(m.cpu.regs[5], 0x1010);
        }
        for (op, expected) in [
            (0x389fe8a4, 0xffff_ffff_ffff_ff82),
            (0x38dfe8a4, 0xffff_ff82),
            (0x789fc8a4, 0xffff_ffff_ffff_ff82),
            (0x78dfc8a4, 0xffff_ff82),
            (0xb89f88a4, 0xffff_ffff_8000_ff82),
        ] {
            m.cpu.pc = 0;
            m.physical_write(code, 4, op)?;
            m.instruction()?;
            assert_eq!(m.cpu.regs[4], expected);
        }
        for (entry, op, base, fault_address, write) in [
            (data | 0x403, 0xf85f08a4, 0x1010, 0x1000, false),
            (data | 0x4c3, 0xf81f08a3, 0x1010, 0x1000, true),
            (data | 0x443, 0xf81f08a3, 0x200c, 0x2000, true),
            (data | 0x443, 0xf85f08a4, 0x200c, 0x2000, false),
        ] {
            m.physical_write(0x3008, 8, entry)?;
            m.physical_write(data, 8, 0x1122)?;
            m.physical_write(data + 4092, 4, 0x1234)?;
            m.physical_write(code, 4, op)?;
            m.cpu.regs[5] = base;
            m.cpu.regs[4] = 0x55;
            m.cpu.pc = 0;
            m.cpu.pan = false;
            m.instruction()?;
            assert_eq!(m.cpu.elr, 0);
            assert_eq!(m.cpu.far, fault_address);
            assert_eq!(m.cpu.esr, (0x25 << 26) | (1 << 25) | (u64::from(write) << 6) | 15);
            assert_eq!(m.cpu.regs[4], 0x55);
            assert_eq!(m.physical_read(data, 8)?, 0x1122);
            assert_eq!(
                m.physical_read(data + 4092, 4)?,
                if write && base == 0x200c { 0x8000_ff82 } else { 0x1234 }
            );
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "mmu/external_abort_tests.rs"]
mod external_abort_tests;

#[cfg(all(feature = "boot-observation", any(target_arch = "wasm32", test)))]
pub(crate) struct ObservedRead {
    pub(crate) value: u64,
    pub(crate) table_pages: [usize; 4],
    pub(crate) table_pages_len: usize,
}

#[cfg(all(feature = "boot-observation", any(target_arch = "wasm32", test)))]
impl Machine {
    pub(crate) fn observer_ram_read(
        &self,
        address: u64,
        width: usize,
        policy: crate::boot_observation::Policy,
    ) -> Result<ObservedRead, crate::boot_observation::Refusal> {
        use crate::boot_observation::{Policy, Refusal};
        if self.cpu.sctlr & 1 == 0
            || address < 0xffff_8000_0000_0000
            || !matches!(width, 1 | 2 | 4 | 8)
            || !address.is_multiple_of(width as u64)
        {
            return Err(Refusal::Pointer);
        }
        let mut trace = DescriptorTrace::default();
        let mapping = self
            .translate_recording(
                TranslationRequest {
                    address,
                    access: if matches!(policy, Policy::Code) {
                        Access::Execute
                    } else {
                        Access::Read
                    },
                    mode: Mode::KernelHandler,
                    pan: self.cpu.pan,
                    kind: TranslationKind::Probe,
                },
                Some(&mut trace),
            )
            .map_err(|_| Refusal::Translation)?;
        if !trace.matches(&self.ram) || mapping.attributes.is_device() {
            return Err(Refusal::Permission);
        }
        let DescriptorTrace::Recording { entries, len } = trace else {
            return Err(Refusal::Permission);
        };
        if len == 0 || len > entries.len() {
            return Err(Refusal::Permission);
        }
        let mut read_only = false;
        let mut user = true;
        let mut no_execute = false;
        let mut table_pages = [0; 4];
        for (index, entry) in entries[..len].iter().enumerate() {
            let (offset, descriptor) = entry.observation_parts();
            table_pages[index] = offset / 4096;
            if index + 1 < len {
                if descriptor & 3 != 3 {
                    return Err(Refusal::Permission);
                }
                read_only |= descriptor & (1 << 62) != 0;
                user &= descriptor & (1 << 61) == 0;
                no_execute |= descriptor & (1 << 59) != 0;
            } else {
                if descriptor & 1 == 0 {
                    return Err(Refusal::Permission);
                }
                read_only |= descriptor & (1 << 7) != 0;
                user &= descriptor & (1 << 6) != 0;
                no_execute |= descriptor & (1 << 53) != 0 || (!read_only && (user || self.cpu.sctlr & (1 << 19) != 0));
            }
        }
        let valid = !user
            && match policy {
                Policy::Code => read_only && !no_execute,
                Policy::ReadOnly => read_only && no_execute,
                Policy::Data => no_execute,
            };
        if !valid {
            return Err(Refusal::Permission);
        }
        let value = self.ram_read(mapping.address, width).map_err(|_| Refusal::Missing)?;
        Ok(ObservedRead {
            value,
            table_pages,
            table_pages_len: len,
        })
    }
}
