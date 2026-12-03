mod decoded;
mod dispatch;
mod execution;

#[cfg(test)]
mod dispatch_tests;

use decoded::{Decoded, LogicalKind, Operands, ShiftedKind};

#[cfg(test)]
mod fp_register_tests;

use crate::{
    Fault, Machine,
    mmu::{DataAccess, DataKind},
    privilege::Mode,
};

fn extend(value: u64, bits: u32) -> u64 {
    (((value << (64 - bits)) as i64) >> (64 - bits)) as u64
}

fn rotate(value: u64, amount: u32, width: u32) -> u64 {
    if width == 32 {
        u64::from((value as u32).rotate_right(amount))
    } else {
        value.rotate_right(amount)
    }
}

enum FeatureIdRegister {
    Pfr0,
    Pfr1,
    Pfr2,
    Zfr0,
    Smfr0,
    Fpfr0,
    Dfr0,
    Dfr1,
    Dfr2,
    Afr0,
    Afr1,
    Isar0,
    Isar1,
    Isar2,
    Isar3,
    Mmfr0,
    Mmfr1,
    Mmfr2,
    Mmfr3,
    Mmfr4,
}

impl FeatureIdRegister {
    fn decode(op: u32) -> Option<Self> {
        Some(match op & !31 {
            0xd538_0400 => Self::Pfr0,
            0xd538_0420 => Self::Pfr1,
            0xd538_0440 => Self::Pfr2,
            0xd538_0480 => Self::Zfr0,
            0xd538_04a0 => Self::Smfr0,
            0xd538_04e0 => Self::Fpfr0,
            0xd538_0500 => Self::Dfr0,
            0xd538_0520 => Self::Dfr1,
            0xd538_0540 => Self::Dfr2,
            0xd538_0580 => Self::Afr0,
            0xd538_05a0 => Self::Afr1,
            0xd538_0600 => Self::Isar0,
            0xd538_0620 => Self::Isar1,
            0xd538_0640 => Self::Isar2,
            0xd538_0660 => Self::Isar3,
            0xd538_0700 => Self::Mmfr0,
            0xd538_0720 => Self::Mmfr1,
            0xd538_0740 => Self::Mmfr2,
            0xd538_0760 => Self::Mmfr3,
            0xd538_0780 => Self::Mmfr4,
            _ => return None,
        })
    }

    fn value(self) -> u64 {
        match self {
            Self::Pfr0 => (1 << 24) | 0x11,
            Self::Dfr0 => (1 << 20) | (1 << 12) | 6,
            Self::Isar0 | Self::Isar1 => 2 << 20,
            Self::Mmfr0 => (15 << 24) | (1 << 20) | 2,
            Self::Mmfr1 => 1 << 20,
            Self::Pfr1
            | Self::Pfr2
            | Self::Zfr0
            | Self::Smfr0
            | Self::Fpfr0
            | Self::Dfr1
            | Self::Dfr2
            | Self::Afr0
            | Self::Afr1
            | Self::Isar2
            | Self::Isar3
            | Self::Mmfr2
            | Self::Mmfr3
            | Self::Mmfr4 => 0,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum WaitKind {
    #[default]
    Interrupt,
    Event,
}

#[derive(Default)]
pub(crate) struct Cpu {
    pub regs: [u64; 31],
    pub vectors: [u128; 32],
    pub pc: u64,
    pub sp: u64,
    pub alternate_sp: u64,
    pub mode: Mode,
    pub flags: u8,
    pub retired: u64,
    pub idle_ticks: u64,
    pub idle: bool,
    pub event: bool,
    pub wait_kind: WaitKind,
    pub daif: u8,
    pub sctlr: u64,
    pub cpacr: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    pub csselr: u64,
    pub os_lock: bool,
    pub tpidr_el0: u64,
    pub tpidrro_el0: u64,
    pub tpidr_el1: u64,
    pub contextidr: u32,
    pub cntkctl: u16,
    pub timers: [crate::timer::Timer; 2],
    pub reservation: Option<crate::exclusive::Reservation>,
    pub debug: crate::debug::DebugRegisters,
    pub single_step: bool,
    pub pan: bool,
    pub vbar: u64,
    pub elr: u64,
    pub spsr: u64,
    pub esr: u64,
    pub far: u64,
    pub translation: crate::mmu::Translation,
}

impl Cpu {
    pub fn resume(&mut self) {
        self.idle = false;
        self.wait_kind = WaitKind::Interrupt;
    }

    pub fn next_counter_event(&self, counter: u64) -> Option<u64> {
        if self.cntkctl & 4 == 0 {
            return None;
        }
        let period = 2_u64 << ((self.cntkctl >> 4) & 15);
        let phase = if self.cntkctl & 8 == 0 { period / 2 } else { 0 };
        let delta = phase.wrapping_sub(counter) & (period - 1);
        Some(if delta == 0 { period } else { delta })
    }

    pub fn record_counter_events(&mut self, previous: u64) {
        if self
            .next_counter_event(previous)
            .is_some_and(|delta| delta <= self.counter().wrapping_sub(previous))
        {
            self.event = true;
        }
    }

    // Baseline AArch64 FP has no optional exception traps, FP16 or alternate handling here.
    pub(super) const FPCR_MASK: u64 = 0x07c0_0000; // AHP, DN, FZ, RMode
    pub(super) const FPSR_MASK: u64 = 0x0800_009f; // QC, IDC, IXC, UFC, OFC, DZC, IOC

    pub(super) fn counter(&self) -> u64 {
        self.retired.wrapping_add(self.idle_ticks)
    }

    pub(crate) fn memory_base(&self, register: usize) -> Result<u64, Fault> {
        let base = self.read(register, true);
        if register == 31 && base & 15 != 0 {
            let alignment_bit = if self.mode.is_user() { 4 } else { 3 };
            if self.sctlr & (1 << alignment_bit) != 0 {
                return Err(Fault::SystemTrap((0x26 << 26) | (1 << 25)));
            }
        }
        Ok(base)
    }

    fn select_sp0(&mut self, use_sp0: bool) {
        self.select_mode(if use_sp0 {
            Mode::KernelThread
        } else {
            Mode::KernelHandler
        });
    }

    fn enter_exception(&mut self, return_pc: u64, syndrome: u64) -> u64 {
        let mode = self.mode as u64;
        let vector_offset = match self.mode {
            Mode::KernelThread => 0,
            Mode::KernelHandler => 0x200,
            Mode::User => 0x400,
        };
        self.elr = return_pc;
        self.esr = syndrome;
        self.spsr = (u64::from(self.flags) << 28)
            | (u64::from(self.pan) << 22)
            | (u64::from(self.single_step) << 21)
            | (u64::from(self.daif) << 6)
            | mode;
        if self.sctlr & (1 << 23) == 0 {
            self.pan = true;
        }
        self.single_step = false;
        self.select_sp0(false);
        self.reservation = None;
        self.daif = 15;
        self.vbar.wrapping_add(vector_offset)
    }

    pub(super) fn read(&self, reg: usize, sp: bool) -> u64 {
        self.regs.get(reg).copied().unwrap_or(if sp { self.sp } else { 0 })
    }

    pub(super) fn write(&mut self, reg: usize, sp: bool, value: u64) {
        if let Some(r) = self.regs.get_mut(reg) {
            *r = value;
        } else if sp {
            self.sp = value;
        }
    }

    pub(crate) fn condition(&self, cond: u32) -> bool {
        let n = self.flags & 8 != 0;
        let z = self.flags & 4 != 0;
        let c = self.flags & 2 != 0;
        let v = self.flags & 1 != 0;
        match cond {
            0 => z,
            1 => !z,
            2 => c,
            3 => !c,
            4 => n,
            5 => !n,
            6 => v,
            7 => !v,
            8 => c && !z,
            9 => !c || z,
            10 => n == v,
            11 => n != v,
            12 => !z && n == v,
            13 => z || n != v,
            _ => true,
        }
    }

    fn arithmetic(&mut self, lhs: u64, rhs: u64, sub: bool, flags: bool, width: u32) -> u64 {
        self.add_with_carry(lhs, if sub { !rhs } else { rhs }, sub, flags, width)
    }

    fn add_with_carry(&mut self, lhs: u64, rhs: u64, carry: bool, flags: bool, width: u32) -> u64 {
        let mask = u64::MAX >> (64 - width);
        let a = lhs & mask;
        let b = rhs & mask;
        let sum = u128::from(a) + u128::from(b) + u128::from(carry);
        let result = sum as u64 & mask;
        if flags {
            let sign = 1u64 << (width - 1);
            let overflow = !(a ^ b) & (a ^ result) & sign != 0;
            self.flags = (u8::from(result & sign != 0) << 3)
                | (u8::from(result == 0) << 2)
                | (u8::from(sum >> width != 0) << 1)
                | u8::from(overflow);
        }
        result
    }
}

impl Machine {
    fn rcpc_transfer(&mut self, op: u32) -> Result<(), Fault> {
        let bytes = 1usize << (op >> 30);
        let rt = (op & 31) as usize;
        let rn = ((op >> 5) & 31) as usize;
        let unscaled = op & (1 << 29) == 0;
        let operation = if unscaled { (op >> 22) & 3 } else { 1 };
        if (operation == 2 && bytes == 8) || (operation == 3 && bytes >= 4) {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        let base = self.cpu.memory_base(rn)?;
        let address = if unscaled {
            base.wrapping_add(extend(u64::from((op >> 12) & 511), 9))
        } else {
            base
        };
        if address & (bytes as u64 - 1) != 0 {
            let access = if operation == 0 {
                crate::Access::Write
            } else {
                crate::Access::Read
            };
            return Err(Fault::Translation {
                address,
                access,
                fsc: 0x21,
            });
        }
        if operation == 0 {
            return self.write_data(
                DataAccess::write(address, bytes, self.cpu.mode, DataKind::Ordered)?,
                u128::from(self.cpu.read(rt, false)),
            );
        }
        let value = self.read_data(DataAccess::read(address, bytes, self.cpu.mode, DataKind::Ordered)?)? as u64;
        let value = match operation {
            2 => extend(value, bytes as u32 * 8),
            3 => u64::from(extend(value, bytes as u32 * 8) as u32),
            _ => value,
        };
        self.cpu.write(rt, false, value);
        Ok(())
    }

    fn transfer_size(&self, op: u32) -> Result<usize, Fault> {
        if op & (1 << 26) != 0 && op & (1 << 23) != 0 {
            if op >> 30 != 0 {
                return Err(Fault::Instruction { pc: self.cpu.pc, op });
            }
            return Ok(16);
        }
        Ok(1usize << (op >> 30))
    }

    fn transfer(&mut self, op: u32, addr: u64, bytes: usize, rt: usize, mode: Mode) -> Result<(), Fault> {
        let opc = (op >> 22) & 3;
        if op & (1 << 26) != 0 {
            self.vector_transfer(addr, bytes, rt, opc & 1 != 0)
        } else {
            match opc {
                0 => self.store_as(addr, bytes, self.cpu.read(rt, false), mode)?,
                1 => {
                    let v = self.read_virtual_as(addr, bytes, crate::Access::Read, mode)?;
                    self.cpu.write(rt, false, v);
                }
                2 if bytes == 8 => {}
                2 | 3 if bytes < 8 && (bytes < 4 || opc == 2) => {
                    let value = extend(
                        self.read_virtual_as(addr, bytes, crate::Access::Read, mode)?,
                        bytes as u32 * 8,
                    );
                    self.cpu
                        .write(rt, false, if opc == 3 { value & u64::from(u32::MAX) } else { value });
                }
                _ => {
                    return Err(Fault::Instruction { pc: self.cpu.pc, op });
                }
            }
            Ok(())
        }
    }

    fn vector_transfer(&mut self, addr: u64, bytes: usize, rt: usize, read: bool) -> Result<(), Fault> {
        if read {
            let operation = DataAccess::read(addr, bytes, self.cpu.mode, DataKind::Simd)?;
            self.cpu.vectors[rt] = self.read_data(operation)?;
        } else {
            let operation = DataAccess::write(addr, bytes, self.cpu.mode, DataKind::Simd)?;
            self.write_data(operation, self.cpu.vectors[rt])?;
        }
        Ok(())
    }
    pub fn instruction(&mut self) -> Result<(), Fault> {
        if self.cpu.idle && !self.wake_from_interrupt() {
            return Ok(());
        }
        if self.cpu.daif & 3 != 3 {
            self.sync_interrupt_lines();
            let offset = if self.cpu.daif & 1 == 0 && self.gic.fiq_pending() {
                Some(0x100)
            } else if self.cpu.daif & 2 == 0 && self.gic.irq_pending() {
                Some(0x80)
            } else {
                None
            };
            if let Some(offset) = offset {
                self.cpu.pc = self.cpu.enter_exception(self.cpu.pc, self.cpu.esr).wrapping_add(offset);
                self.cpu.resume();
            }
        }
        match self.execute() {
            Err(Fault::SystemTrap(syndrome)) => {
                self.cpu.pc = self.cpu.enter_exception(self.cpu.pc, syndrome);
                Ok(())
            }
            Err(Fault::SoftwareStep) => {
                let class = if self.cpu.mode.is_user() { 0x32 } else { 0x33 };
                self.cpu.pc = self.cpu.enter_exception(self.cpu.pc, (class << 26) | (1 << 25) | 0x22);
                Ok(())
            }
            Err(Fault::Debug { address, access }) => {
                let syndrome = if access == crate::Access::Execute {
                    (0x31 << 26) | (1 << 25) | 0x22
                } else {
                    self.cpu.far = address;
                    (0x35 << 26) | (1 << 25) | (u64::from(access == crate::Access::Write) << 6) | 0x22
                };
                let syndrome = syndrome - (u64::from(self.cpu.mode.is_user()) << 26);
                self.cpu.pc = self.cpu.enter_exception(self.cpu.pc, syndrome);
                Ok(())
            }
            Err(Fault::Translation { address, access, fsc }) => {
                let ec =
                    (if access == crate::Access::Execute { 0x20 } else { 0x24 }) + u64::from(!self.cpu.mode.is_user());
                self.cpu.far = address;
                let syndrome =
                    (ec << 26) | (1 << 25) | (u64::from(access == crate::Access::Write) << 6) | u64::from(fsc);
                self.cpu.pc = self.cpu.enter_exception(self.cpu.pc, syndrome);
                Ok(())
            }
            outcome => outcome,
        }
    }

    fn execute_decoded(&mut self, decoded: Decoded, pc: u64, op: u32) -> Result<(), Fault> {
        let Decoded {
            dst,
            src,
            other,
            width,
            mask,
            operands,
        } = decoded;
        let (dst, src, other, width) = (usize::from(dst), usize::from(src), usize::from(other), u32::from(width));
        match operands {
            Operands::Fallback => unreachable!(),
            Operands::Invalid => return Err(Fault::Instruction { pc, op }),
            Operands::VariableShift(kind) => {
                let value = self.cpu.read(src, false) & mask;
                let shift = (self.cpu.read(other, false) as u32) & (width - 1);
                self.cpu.write(dst, false, kind.apply(value, shift, width) & mask);
            }
            Operands::Bitfield {
                r,
                s,
                opc,
                write,
                top_mask,
            } => {
                let value = self.cpu.read(src, false) & mask;
                let prior = self.cpu.read(dst, false) & mask;
                let mut low = rotate(value, u32::from(r), width) & write;
                let top = match opc {
                    decoded::BitfieldKind::Signed if value & (1u64 << s) != 0 => mask,
                    decoded::BitfieldKind::Insert => {
                        low |= prior & !write;
                        prior
                    }
                    _ => 0,
                };
                self.cpu
                    .write(dst, false, ((top & !top_mask) | (low & top_mask)) & mask);
            }
            Operands::LogicalImmediate { bitmask, kind } => {
                let source = self.cpu.read(src, false);
                let result = kind.apply(source, bitmask) & mask;
                if matches!(kind, LogicalKind::AndFlags) {
                    self.cpu.flags = (u8::from(result >> (width - 1) != 0) << 3) | (u8::from(result == 0) << 2);
                }
                self.cpu.write(dst, !matches!(kind, LogicalKind::AndFlags), result);
            }
            Operands::Extract(shift) => {
                let high = u128::from(self.cpu.read(src, false) & mask);
                let low = u128::from(self.cpu.read(other, false) & mask);
                let value = ((high << width) | low) >> shift;
                self.cpu.write(dst, false, value as u64 & mask);
            }
            Operands::AddSubImmediate { imm, subtract, flags } => {
                let value = self
                    .cpu
                    .arithmetic(self.cpu.read(src, true), imm, subtract, flags, width);
                self.cpu.write(dst, !flags, value);
            }
            Operands::ShiftedRegister { shift, amount, kind } => {
                let rhs = shift.apply(self.cpu.read(other, false) & mask, u32::from(amount), width);
                let lhs = self.cpu.read(src, false);
                let value = match kind {
                    ShiftedKind::Arithmetic { subtract, flags } => {
                        self.cpu.arithmetic(lhs, rhs, subtract, flags, width)
                    }
                    ShiftedKind::Logical { kind, invert } => {
                        let rhs = if invert { !rhs } else { rhs };
                        let value = kind.apply(lhs, rhs);
                        if matches!(kind, LogicalKind::AndFlags) {
                            let value = value & mask;
                            self.cpu.flags = (u8::from(value >> (width - 1) != 0) << 3) | (u8::from(value == 0) << 2);
                        }
                        value
                    }
                };
                self.cpu.write(dst, false, value & mask);
            }
        }
        Ok(())
    }
}
