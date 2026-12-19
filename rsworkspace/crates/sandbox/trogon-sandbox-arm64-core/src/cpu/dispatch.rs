#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PrimaryClass {
    DpImm,
    BranchSys,
    LoadStore,
    DpReg,
    SimdFp,
    Other,
}

impl PrimaryClass {
    pub(super) fn from_opcode(op: u32) -> Self {
        match (op >> 25) & 0b1111 {
            0b1000 | 0b1001 => Self::DpImm,
            0b1010 | 0b1011 => Self::BranchSys,
            0b0100 | 0b0110 | 0b1100 | 0b1110 => Self::LoadStore,
            0b0101 | 0b1101 => Self::DpReg,
            0b0111 | 0b1111 => Self::SimdFp,
            _ => Self::Other,
        }
    }
}

pub(super) fn is_control_transfer(op: u32) -> bool {
    op & 0x7c00_0000 == 0x1400_0000
        || matches!(op & 0xffff_fc1f, 0xd61f_0000 | 0xd63f_0000 | 0xd65f_0000)
        || op & 0xff00_0010 == 0x5400_0000
        || op & 0x7e00_0000 == 0x3400_0000
        || op & 0x7e00_0000 == 0x3600_0000
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DispatchKind {
    VariableShift,
    Bitfield,
    LogicalImmediate,
    Extract,
    AddSubImmediate,
    ShiftedRegister,
}

#[derive(Clone, Copy)]
pub(super) struct Opcode(u32);

impl Opcode {
    pub(super) const fn new(bits: u32) -> Self {
        Self(bits)
    }

    pub(super) const fn bits(self) -> u32 {
        self.0
    }

    pub(super) fn classify(self) -> Option<DispatchKind> {
        let op = self.0;
        match op {
            _ if op & 0x7fe0_f000 == 0x1ac0_2000 => Some(DispatchKind::VariableShift),
            _ if op & 0x1f80_0000 == 0x1300_0000 => Some(DispatchKind::Bitfield),
            _ if op & 0x1f80_0000 == 0x1200_0000 => Some(DispatchKind::LogicalImmediate),
            _ if op & 0x7fa0_0000 == 0x1380_0000 => Some(DispatchKind::Extract),
            _ if op & 0x1f80_0000 == 0x1100_0000 => Some(DispatchKind::AddSubImmediate),
            _ if op & 0x1f20_0000 == 0x0b00_0000 || op & 0x1f00_0000 == 0x0a00_0000 => {
                Some(DispatchKind::ShiftedRegister)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
