use crate::{Fault, processor_mode::Mode, wait_kind::WaitKind};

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
    pub timers: [crate::timer_state::Timer; 2],
    pub reservation: Option<crate::reservation::Reservation>,
    pub debug: crate::debug_registers::DebugRegisters,
    pub single_step: bool,
    pub pan: bool,
    pub uao: bool,
    pub vbar: u64,
    pub elr: u64,
    pub spsr: u64,
    pub esr: u64,
    pub far: u64,
    pub translation: crate::translation_registers::Translation,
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

    pub(crate) fn select_sp0(&mut self, use_sp0: bool) {
        self.select_mode(if use_sp0 {
            Mode::KernelThread
        } else {
            Mode::KernelHandler
        });
    }

    pub(crate) fn enter_exception(&mut self, return_pc: u64, syndrome: u64) -> u64 {
        let mode = self.mode as u64;
        let vector_offset = match self.mode {
            Mode::KernelThread => 0,
            Mode::KernelHandler => 0x200,
            Mode::User => 0x400,
        };
        self.elr = return_pc;
        self.esr = syndrome;
        self.spsr = (u64::from(self.flags) << 28)
            | (u64::from(self.uao) << 23)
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

    pub(crate) fn arithmetic(&mut self, lhs: u64, rhs: u64, sub: bool, flags: bool, width: u32) -> u64 {
        self.add_with_carry(lhs, if sub { !rhs } else { rhs }, sub, flags, width)
    }

    pub(crate) fn add_with_carry(&mut self, lhs: u64, rhs: u64, carry: bool, flags: bool, width: u32) -> u64 {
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

impl Cpu {
    pub fn is_feature_id_read(op: u32) -> bool {
        op & 0xffff_f800 == 0xd538_0000 && op & 0x600 != 0
    }

    pub fn select_mode(&mut self, mode: Mode) {
        if self.mode.uses_sp0() != mode.uses_sp0() {
            std::mem::swap(&mut self.sp, &mut self.alternate_sp);
        }
        self.mode = mode;
    }

    pub fn simd_allowed(&self) -> bool {
        let fpen = (self.cpacr >> 20) & 3;
        fpen == 3 || (fpen == 1 && !self.mode.is_user())
    }

    pub fn require_simd(&self) -> Result<(), Fault> {
        if self.simd_allowed() {
            Ok(())
        } else {
            Err(Fault::SystemTrap((7 << 26) | (1 << 25)))
        }
    }

    pub fn check_system_access(&self, op: u32) -> Result<(), Fault> {
        // FPCR and FPSR use the FP access trap at either exception level.
        if op & 0xffdf_ffc0 == 0xd51b_4400 {
            return self.require_simd();
        }
        if !self.mode.is_user() {
            return Ok(());
        }
        if Self::is_feature_id_read(op) || op & !31 == 0xd538_c100 {
            return Err(Fault::Instruction { pc: self.pc, op });
        }
        if op == 0xd69f_03e0 {
            return Err(Fault::SystemTrap(1 << 25));
        }
        if op & 0xffc0_0000 != 0xd500_0000 {
            return Ok(());
        }
        let allowed = match op & 0xffff_ffe0 {
            0xd53b_4200 | 0xd51b_4200 | 0xd53b_d040 | 0xd51b_d040 | 0xd53b_d060 => true,
            0xd53b_4220 | 0xd51b_4220 => self.sctlr & (1 << 9) != 0,
            _ if matches!(op & 0xffff_f0ff, 0xd503_40df | 0xd503_40ff) => self.sctlr & (1 << 9) != 0,
            0xd53b_e000 => self.cntkctl & 3 != 0,
            0xd53b_e020 => self.cntkctl & 1 != 0,
            0xd53b_e040 => self.cntkctl & 2 != 0,
            0xd53b_0020 => self.sctlr & (1 << 15) != 0,
            0xd53b_00e0 => true,
            0xd50b_7420 => self.sctlr & (1 << 14) != 0,
            0xd50b_7b20 | 0xd50b_7a20 | 0xd50b_7e20 | 0xd50b_7520 => self.sctlr & (1 << 26) != 0,
            _ if op & 0xffdf_fe00 == 0xd51b_e200 => {
                let enable = if op & (1 << 8) != 0 { 8 } else { 9 };
                self.cntkctl & (1 << enable) != 0
            }
            _ if op & 0xffff_f01f == 0xd503_301f => true,
            _ if op & 0xffff_f01f == 0xd503_201f => true,
            _ => false,
        };
        if allowed {
            return Ok(());
        }
        if op & 0xffd8_0000 == 0xd518_0000 && ((op >> 16) & 7) == 3 {
            let iss = (((op >> 19) & 3) << 20)
                | (((op >> 5) & 7) << 17)
                | (((op >> 16) & 7) << 14)
                | (((op >> 12) & 15) << 10)
                | ((op & 31) << 5)
                | (((op >> 8) & 15) << 1)
                | ((op >> 21) & 1);
            Err(Fault::SystemTrap((0x18 << 26) | (1 << 25) | u64::from(iss)))
        } else {
            Err(Fault::SystemTrap(1 << 25))
        }
    }
}
