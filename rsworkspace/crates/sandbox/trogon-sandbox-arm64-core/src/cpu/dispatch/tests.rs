use super::{DispatchKind, Opcode, PrimaryClass, is_control_transfer};
use crate::cpu::decoded::{Decoded, Operands};

#[test]
fn unsigned_offset_decodes_without_joining_the_integer_families() {
    for op in [0xf940_0000, 0xf900_0000, 0xb940_0000, 0x3940_0000, 0x3dc0_0000] {
        assert_eq!(Opcode::new(op).classify(), None, "{op:08x}");
        assert!(matches!(Decoded::new(op).operands, Operands::UnsignedOffset));
    }
    for op in [0xf840_0000, 0x1400_0000, 0xd503_201f] {
        assert!(matches!(Decoded::new(op).operands, Operands::Fallback));
    }
}

#[test]
fn control_transfers_stay_on_fallback_without_joining_the_integer_families() {
    for op in [
        0x1400_0004,
        0x9400_0004,
        0x5400_0000,
        0x3400_0000,
        0xb400_0000,
        0x3600_0000,
        0xd61f_0000,
        0xd63f_0000,
        0xd65f_0000,
    ] {
        assert_eq!(Opcode::new(op).classify(), None, "{op:08x}");
        assert!(matches!(Decoded::new(op).operands, Operands::Fallback), "{op:08x}");
        assert!(is_control_transfer(op), "{op:08x}");
    }
    for op in [0xd503_201f, 0xd538_0000, 0xd69f_03e0, 0x5400_0010, 0xf940_0000] {
        assert!(!is_control_transfer(op), "{op:08x}");
    }
}

#[test]
fn pair_transfers_stay_on_fallback_without_joining_the_integer_families() {
    for op in [0xa940_0000, 0xa900_0000, 0x2940_0000, 0x2d40_0000, 0xad40_0000] {
        assert_eq!(Opcode::new(op).classify(), None, "{op:08x}");
        assert!(matches!(Decoded::new(op).operands, Operands::Fallback));
        assert!(!matches!(Decoded::new(op).operands, Operands::UnsignedOffset));
    }
}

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

#[test]
fn primary_class_routes_fallback_families_and_reserved_groups() {
    for (op, class) in [
        (0x1000_0000, PrimaryClass::DpImm),
        (0x1280_0000, PrimaryClass::DpImm),
        (0x1400_0000, PrimaryClass::BranchSys),
        (0xd503_201f, PrimaryClass::BranchSys),
        (0xd69f_03e0, PrimaryClass::BranchSys),
        (0xf940_0000, PrimaryClass::LoadStore),
        (0xf900_0000, PrimaryClass::LoadStore),
        (0x3dc0_0000, PrimaryClass::LoadStore),
        (0xf840_0000, PrimaryClass::LoadStore),
        (0x1800_0000, PrimaryClass::LoadStore),
        (0x9b40_7c00, PrimaryClass::DpReg),
        (0x1a80_0000, PrimaryClass::DpReg),
        (0x1e20_0800, PrimaryClass::SimdFp),
        (0x1e22_4000, PrimaryClass::SimdFp),
        (0x0e20_1c00, PrimaryClass::SimdFp),
        (0x0000_0000, PrimaryClass::Other),
        (0x0400_0000, PrimaryClass::Other),
        (0x0a00_0000, PrimaryClass::DpReg),
    ] {
        assert_eq!(PrimaryClass::from_opcode(op), class, "{op:08x}");
    }
}

#[test]
fn control_transfer_masks_cover_branches_and_leave_system_encodings() {
    for op in [
        0x1400_0004,
        0x9400_0004,
        0x5400_0000,
        0x5400_0001,
        0x3400_0000,
        0x3500_0000,
        0xb400_0000,
        0x3600_0000,
        0x3700_0000,
        0xd61f_0000,
        0xd63f_0000,
        0xd65f_0000,
    ] {
        assert!(is_control_transfer(op), "{op:08x}");
        assert_eq!(PrimaryClass::from_opcode(op), PrimaryClass::BranchSys, "{op:08x}");
    }
    for op in [
        0xd503_201f,
        0xd503_205f,
        0xd503_207f,
        0xd538_0000,
        0xd53b_e020,
        0xd69f_03e0,
        0xd400_0001,
        0xd420_0000,
        0x5400_0010,
        0xd440_0000,
    ] {
        assert!(!is_control_transfer(op), "{op:08x}");
    }
}
