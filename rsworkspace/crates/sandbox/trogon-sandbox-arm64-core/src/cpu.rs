pub(crate) use crate::{cpu_state::Cpu, wait_kind::WaitKind};
mod decoded;
mod dispatch;
mod execution;
mod fallback;

#[cfg(test)]
mod simd_tests;
#[cfg(test)]
mod undefined_tests;

#[cfg(test)]
mod dispatch_tests;

use decoded::{Decoded, LogicalKind, Operands, ShiftedKind};

#[cfg(test)]
mod fp_register_tests;

#[cfg(test)]
mod uao_tests;

use crate::{
    Fault, Machine,
    mmu::{DataAccess, DataKind},
    processor_mode::Mode,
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
            Self::Isar0 => (2 << 20) | (1 << 12) | (1 << 8) | (2 << 4),
            Self::Isar1 => 2 << 20,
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

impl Machine {
    fn is_permanently_undefined(op: u32) -> bool {
        // UDF #imm16 and the armv7 trap words XNU uses for debugger traps.
        op & 0xffff_0000 == 0 || matches!(op, 0xe7ff_defe | 0xe7ff_deff)
    }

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
            Err(Fault::Instruction { pc, op }) if Self::is_permanently_undefined(op) => {
                self.cpu.pc = self.cpu.enter_exception(pc, 1 << 25);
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
            Operands::UnsignedOffset => self.execute_unsigned_offset(op, src, dst)?,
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
