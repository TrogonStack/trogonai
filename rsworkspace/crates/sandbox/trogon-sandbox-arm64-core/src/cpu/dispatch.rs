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
mod tests {
    use super::{DispatchKind, Opcode};

    #[test]
    fn classification_keeps_state_dependent_and_control_operations_on_fallback() {
        for op in [
            0xd503_201f,
            0xd503_205f,
            0xd503_207f,
            0xd53b_4200,
            0xd51b_4200,
            0xd538_4100,
            0xd518_4100,
            0xd538_0000,
            0xd69f_03e0,
            0x1400_0000,
            0xf940_0000,
            0xf900_0000,
            0xffff_ffff,
        ] {
            assert_eq!(Opcode::new(op).classify(), None, "{op:08x}");
        }
    }

    #[test]
    fn classification_preserves_width_register_and_operand_bits() {
        for (bits, kind) in [
            (0x1ac0_2000, DispatchKind::VariableShift),
            (0x1300_0000, DispatchKind::Bitfield),
            (0x1200_0000, DispatchKind::LogicalImmediate),
            (0x1380_0000, DispatchKind::Extract),
            (0x1100_0000, DispatchKind::AddSubImmediate),
            (0x0b00_0000, DispatchKind::ShiftedRegister),
            (0x0a00_0000, DispatchKind::ShiftedRegister),
        ] {
            for operands in [0, 0x8000_0000, 0x0000_03ff, 0x8000_03ff] {
                let op = bits | operands;
                assert_eq!(Opcode::new(op).bits(), op);
                assert_eq!(Opcode::new(op).classify(), Some(kind));
            }
        }
    }
}
