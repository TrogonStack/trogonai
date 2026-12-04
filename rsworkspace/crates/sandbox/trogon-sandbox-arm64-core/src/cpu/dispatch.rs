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
