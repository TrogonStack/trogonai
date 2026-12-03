use crate::{Fault, cpu::Cpu};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Mode {
    User = 0,
    KernelThread = 4,
    #[default]
    KernelHandler = 5,
}

impl Mode {
    pub fn from_pstate(pstate: u64) -> Option<Self> {
        match pstate & 31 {
            0 => Some(Self::User),
            4 => Some(Self::KernelThread),
            5 => Some(Self::KernelHandler),
            _ => None,
        }
    }

    pub fn uses_sp0(self) -> bool {
        self != Self::KernelHandler
    }

    pub fn is_user(self) -> bool {
        self == Self::User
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
