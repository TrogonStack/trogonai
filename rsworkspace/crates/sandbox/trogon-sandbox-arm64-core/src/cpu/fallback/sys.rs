use super::super::*;
#[cfg(any(target_arch = "wasm32", test))]
use crate::ram_clone::constants::{ACK, POLL, SEED};

impl Machine {
    pub(super) fn execute_sys(&mut self, decoded: Decoded, pc: u64, op: u32, mut next: u64) -> Result<u64, Fault> {
        let Decoded { dst, .. } = decoded;
        let dst = usize::from(dst);
        let bad = || Fault::Instruction { pc, op };
        match op {
            #[cfg(any(target_arch = "wasm32", test))]
            _ if matches!(op & !31, POLL | SEED | ACK) && self.clone_register(op, dst)? => {}
            _ if matches!(op & 0xfff0_0000, 0xd530_0000 | 0xd510_0000) && self.interrupt_register(op, dst) => {}
            _ if op & 0xffff_ffe0 == 0xd53b_4400 => self.cpu.write(dst, false, self.cpu.fpcr),
            _ if op & 0xffff_ffe0 == 0xd53b_4420 => self.cpu.write(dst, false, self.cpu.fpsr),
            _ if op & 0xffff_ffe0 == 0xd51b_4400 => self.cpu.fpcr = self.cpu.read(dst, false) & Cpu::FPCR_MASK,
            _ if op & 0xffff_ffe0 == 0xd51b_4420 => self.cpu.fpsr = self.cpu.read(dst, false) & Cpu::FPSR_MASK,
            _ if Cpu::is_feature_id_read(op) => {
                self.cpu.write(
                    dst,
                    false,
                    FeatureIdRegister::decode(op).map_or(0, FeatureIdRegister::value),
                );
            }
            _ if op & 0xffff_ffe0 == 0xd53b_4200 => self.cpu.write(dst, false, u64::from(self.cpu.flags) << 28),
            _ if op & 0xffff_ffe0 == 0xd51b_4200 => self.cpu.flags = ((self.cpu.read(dst, false) >> 28) & 15) as u8,
            _ if op & 0xffff_ffe0 == 0xd510_0240 => self.cpu.debug.monitor = self.cpu.read(dst, false) as u32,
            _ if op & 0xffff_ffe0 == 0xd530_0240 => self.cpu.write(dst, false, u64::from(self.cpu.debug.monitor)),
            _ if op & 0xffdf_f080 == 0xd510_0080 => self.debug_comparator(op)?,
            // MIDR uses the implementer code reserved for software. MPIDR describes this one-CPU machine.
            _ if op & 0xffff_ffe0 == 0xd538_0000 => self.cpu.write(dst, false, 0x000f_0010),
            _ if op & 0xffff_ffe0 == 0xd538_00a0 => self.cpu.write(dst, false, 0xc000_0000),
            _ if op & 0xffff_ffe0 == 0xd538_00c0 => self.cpu.write(dst, false, 0),
            // This machine has coherent RAM with 64-byte cache lines and an uncached table walker.
            _ if op & 0xffff_ffe0 == 0xd539_0020 => self.cpu.write(dst, false, 0), // CLIDR_EL1: no cache levels.
            // No CSSELR value selects an implemented cache. CCSIDR permits an unknown value in this case.
            _ if op & 0xffff_ffe0 == 0xd539_0000 => self.cpu.write(dst, false, 0),
            _ if op & 0xffff_ffe0 == 0xd51a_0000 => self.cpu.csselr = self.cpu.read(dst, false) & 15,
            _ if op & 0xffff_ffe0 == 0xd53a_0000 => self.cpu.write(dst, false, self.cpu.csselr),
            _ if op & 0xffff_ffe0 == 0xd51b_d040 => self.cpu.tpidr_el0 = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd53b_d040 => self.cpu.write(dst, false, self.cpu.tpidr_el0),
            _ if op & 0xffff_ffe0 == 0xd51b_d060 => self.cpu.tpidrro_el0 = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd53b_d060 => self.cpu.write(dst, false, self.cpu.tpidrro_el0),
            _ if op & 0xffff_ffe0 == 0xd518_d080 => self.cpu.tpidr_el1 = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_d080 => self.cpu.write(dst, false, self.cpu.tpidr_el1),
            _ if op & 0xffff_ffe0 == 0xd518_d020 => self.cpu.contextidr = self.cpu.read(dst, false) as u32,
            _ if op & 0xffff_ffe0 == 0xd538_d020 => self.cpu.write(dst, false, u64::from(self.cpu.contextidr)),
            _ if op & 0xffff_ffe0 == 0xd510_1080 => self.cpu.os_lock = self.cpu.read(dst, false) & 1 != 0,
            _ if op & 0xffff_ffe0 == 0xd530_1180 => self.cpu.write(dst, false, 8 | (u64::from(self.cpu.os_lock) << 1)),
            _ if op & 0xffff_ffe0 == 0xd53b_0020 => self.cpu.write(dst, false, 0xb444_c004),
            _ if op & 0xffff_ffe0 == 0xd53b_00e0 => {
                let prohibited = self.cpu.mode.is_user() && self.cpu.sctlr & (1 << 14) == 0;
                self.cpu.write(dst, false, 4 | (u64::from(prohibited) << 4));
            }
            _ if op & 0xffff_ffe0 == 0xd50b_7420 => {
                let addr = self.cpu.read(dst, false) & !63;
                for offset in (0..64).step_by(8) {
                    self.write_data(
                        DataAccess::write(addr + offset, 8, self.cpu.mode, DataKind::CacheZero)?,
                        0,
                    )?;
                }
            }
            _ if matches!(
                op & 0xffff_ffe0,
                0xd50b_7b20 | 0xd50b_7a20 | 0xd50b_7e20 | 0xd508_7620 | 0xd50b_7520
            ) => {}
            0xd508_751f | 0xd508_711f | 0xd508_871f | 0xd508_831f => {}
            _ if matches!(
                op & 0xffff_ffe0,
                0xd508_8720
                    | 0xd508_8320
                    | 0xd508_8740
                    | 0xd508_8340
                    | 0xd508_8760
                    | 0xd508_8360
                    | 0xd508_87a0
                    | 0xd508_83a0
                    | 0xd508_87e0
                    | 0xd508_83e0
            ) => {}
            _ if op & 0xffff_ffe0 == 0xd53b_e000 => self.cpu.write(dst, false, self.board_clock.hertz()),
            _ if op & 0xffff_ffe0 == 0xd518_e100 => self.cpu.cntkctl = (self.cpu.read(dst, false) & 0x3ff) as u16,
            _ if op & 0xffff_ffe0 == 0xd538_e100 => self.cpu.write(dst, false, u64::from(self.cpu.cntkctl)),
            _ if op & 0xffdf_fe00 == 0xd51b_e200 => self.timer_register(op)?,
            _ if matches!(op & 0xffff_ffe0, 0xd53b_e020 | 0xd53b_e040) => {
                self.cpu.write(dst, false, self.cpu.counter())
            }
            _ if op & 0xffff_ff80 == 0xd508_7800 => self.address_translate(op)?,
            _ if op & 0xffff_ffe0 == 0xd538_7400 => self.cpu.write(dst, false, self.cpu.translation.par),
            _ if op & 0xffff_ffe0 == 0xd518_7400 => self.cpu.translation.par = self.cpu.read(dst, false),
            0xd500_409f | 0xd500_419f => self.cpu.pan = op & 0x100 != 0,
            _ if op & 0xffff_ffe0 == 0xd518_4260 => self.cpu.pan = self.cpu.read(dst, false) & (1 << 22) != 0,
            _ if op & 0xffff_ffe0 == 0xd538_4260 => self.cpu.write(dst, false, u64::from(self.cpu.pan) << 22),
            _ if op & 0xffff_ffe0 == 0xd518_4280 => self.cpu.uao = self.cpu.read(dst, false) & (1 << 23) != 0,
            _ if op & 0xffff_ffe0 == 0xd538_4280 => self.cpu.write(dst, false, u64::from(self.cpu.uao) << 23),
            _ if op & 0xffff_ffe0 == 0xd518_2000 => self.cpu.translation.ttbr[0] = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd518_2020 => self.cpu.translation.ttbr[1] = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd518_2040 => self.cpu.translation.tcr = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd518_a200 => self.cpu.translation.mair = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_2000 => self.cpu.write(dst, false, self.cpu.translation.ttbr[0]),
            _ if op & 0xffff_ffe0 == 0xd538_2020 => self.cpu.write(dst, false, self.cpu.translation.ttbr[1]),
            _ if op & 0xffff_ffe0 == 0xd538_2040 => self.cpu.write(dst, false, self.cpu.translation.tcr),
            _ if op & 0xffff_ffe0 == 0xd538_a200 => self.cpu.write(dst, false, self.cpu.translation.mair),
            _ if op & 0xffff_f0ff == 0xd503_305f => self.cpu.reservation = None,
            0xd500_40bf | 0xd500_41bf => self.cpu.select_sp0(op & 0x100 == 0),
            _ if op & 0xffff_ffe0 == 0xd518_4200 => self.cpu.select_sp0(self.cpu.read(dst, false) & 1 == 0),
            _ if op & 0xffff_ffe0 == 0xd538_4200 => self.cpu.write(dst, false, u64::from(!self.cpu.mode.uses_sp0())),
            _ if op & 0xffff_ffe0 == 0xd518_4100 && !self.cpu.mode.uses_sp0() => {
                self.cpu.alternate_sp = self.cpu.read(dst, false)
            }
            _ if op & 0xffff_ffe0 == 0xd538_4100 && !self.cpu.mode.uses_sp0() => {
                self.cpu.write(dst, false, self.cpu.alternate_sp)
            }
            _ if op & 0xffff_ffe0 == 0xd518_c000 => self.cpu.vbar = self.cpu.read(dst, false) & !2047,
            _ if op & 0xffff_ffe0 == 0xd538_c000 => self.cpu.write(dst, false, self.cpu.vbar),
            _ if op & 0xffff_ffe0 == 0xd518_4020 => self.cpu.elr = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_4020 => self.cpu.write(dst, false, self.cpu.elr),
            _ if op & 0xffff_ffe0 == 0xd518_4000 => self.cpu.spsr = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_4000 => self.cpu.write(dst, false, self.cpu.spsr),
            _ if op & 0xffff_ffe0 == 0xd518_5200 => self.cpu.esr = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_5200 => self.cpu.write(dst, false, self.cpu.esr),
            _ if op & 0xffff_ffe0 == 0xd518_6000 => self.cpu.far = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_6000 => self.cpu.write(dst, false, self.cpu.far),
            _ if op & 0xffe0_001f == 0xd400_0001 || op & 0xffe0_001f == 0xd420_0000 => {
                let svc = op & 1 != 0;
                let syndrome = (if svc { 0x15 } else { 0x3c }) << 26 | (1 << 25) | u64::from((op >> 5) & 0xffff);
                next = self.cpu.enter_exception(if svc { next } else { pc }, syndrome);
            }
            0xd69f_03e0 => {
                let mode = Mode::from_pstate(self.cpu.spsr).ok_or_else(bad)?;
                self.cpu.select_mode(mode);
                self.cpu.single_step = self.cpu.spsr & (1 << 21) != 0;
                self.cpu.uao = self.cpu.spsr & (1 << 23) != 0;
                self.cpu.pan = self.cpu.spsr & (1 << 22) != 0;
                self.cpu.flags = ((self.cpu.spsr >> 28) & 15) as u8;
                self.cpu.daif = ((self.cpu.spsr >> 6) & 15) as u8;
                next = self.cpu.elr;
            }
            _ if op & 0xffff_f0df == 0xd503_40df => {
                let bits = ((op >> 8) & 15) as u8;
                if op & 0x20 == 0 {
                    self.cpu.daif |= bits;
                } else {
                    self.cpu.daif &= !bits;
                }
            }
            // Device and RAM operations retire in order in this single-core interpreter.
            0xd503_3fdf => {}
            _ if matches!(op & 0xffff_f0ff, 0xd503_309f | 0xd503_30bf) => {}
            _ if op & 0xffff_ffe0 == 0xd538_4240 => self.cpu.write(dst, false, 4),
            _ if op & 0xffff_ffe0 == 0xd53b_4220 => self.cpu.write(dst, false, u64::from(self.cpu.daif) << 6),
            _ if op & 0xffff_ffe0 == 0xd51b_4220 => self.cpu.daif = ((self.cpu.read(dst, false) >> 6) & 15) as u8,
            _ if op & 0xffff_ffe0 == 0xd538_1000 => self.cpu.write(dst, false, self.cpu.sctlr),
            _ if op & 0xffff_ffe0 == 0xd538_1040 => self.cpu.write(dst, false, self.cpu.cpacr),
            _ if op & 0xffff_ffe0 == 0xd538_c100 => {
                self.sync_interrupt_lines();
                self.cpu.write(
                    dst,
                    false,
                    (u64::from(self.gic.irq_pending()) << 7) | (u64::from(self.gic.fiq_pending()) << 6),
                );
            }
            _ if op & 0xffff_ffe0 == 0xd518_1000 => {
                let value = self.cpu.read(dst, false);
                if value & (1 << 25) != 0 {
                    return Err(bad());
                }
                self.cpu.sctlr = value;
            }
            _ if op & 0xffff_ffe0 == 0xd518_1040 => self.cpu.cpacr = self.cpu.read(dst, false),
            0xd503_209f | 0xd503_20bf => self.cpu.event = true,
            0xd503_205f => {
                if self.cpu.event {
                    self.cpu.event = false;
                } else {
                    if self.cpu.mode.is_user() && self.cpu.sctlr & (1 << 18) == 0 {
                        return Err(Fault::SystemTrap((1 << 26) | (1 << 25) | (0x1e << 20) | 1));
                    }
                    self.cpu.idle = self.input.is_empty();
                    self.cpu.wait_kind = if self.cpu.idle {
                        WaitKind::Event
                    } else {
                        WaitKind::Interrupt
                    };
                }
            }
            0xd503_207f => {
                if self.cpu.mode.is_user() && self.cpu.sctlr & (1 << 16) == 0 {
                    return Err(Fault::SystemTrap((1 << 26) | (1 << 25) | (0x1e << 20)));
                }
                self.cpu.wait_kind = WaitKind::Interrupt;
                self.cpu.idle = self.input.is_empty();
            }
            // Optional HINT features are unadvertised; this interpreter does not speculate or schedule hardware threads.
            _ if op & 0xffff_f01f == 0xd503_201f => {}
            _ => return Err(bad()),
        }
        Ok(next)
    }
}
