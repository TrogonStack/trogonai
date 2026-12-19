use super::*;

#[test]
fn scalar_fused_multiply_subtract_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let program = [
        0xd2a0_0600,
        0xd518_1040,
        0x1c00_00a0,
        0x1c00_00a1,
        0x1f01_8000, // fmsub s0, s0, s1, s0
        0x1000_0083,
        0xbd00_0060,
        0x4040_0000, // 3.0f32
        0x4000_0000, // 2.0f32
        0,
    ];
    let mut machine = Machine::boot(&image(&program), 1)?;
    for _ in 0..8 {
        machine.instruction()?;
    }
    assert_eq!(machine.load(0x4000_1064, 4)?, 0xc040_0000);
    Ok(())
}

#[test]
fn scalar_precision_conversion_decodes_the_faulting_guest_instruction() -> Result<(), Fault> {
    let program = [
        0xd2a0_0600,
        0xd518_1040,
        0x1c00_0081,
        0x1e22_c021, // fcvt d1, s1
        0x1000_0083,
        0xfd00_0061,
        0x3f80_0000, // 1.0f32
        0,
        0,
        0,
    ];
    let mut machine = Machine::boot(&image(&program), 1)?;
    for _ in 0..7 {
        machine.instruction()?;
    }
    assert_eq!(machine.load(0x4000_1060, 8)?, 0x3ff0_0000_0000_0000);
    Ok(())
}

#[test]
fn scalar_float_to_unsigned_integer_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let program = [
        0xd2a0_0600,
        0xd518_1040,
        0x1c00_0081,
        0x1e39_0022, // fcvtzu w2, s1
        0x1000_0063,
        0xb900_0062,
        0x4079_999a, // 3.9f32
        0,
    ];
    let mut machine = Machine::boot(&image(&program), 1)?;
    for _ in 0..7 {
        machine.instruction()?;
    }
    assert_eq!(machine.load(0x4000_105c, 4)?, 3);
    Ok(())
}

#[test]
fn scalar_fmov_double_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let result = vector_instruction(0x1e60_4000, [0xff; 16])?;
    assert_eq!(result, u128::from(u64::MAX).to_le_bytes());
    Ok(())
}

#[test]
fn scalar_float_register_moves_and_signs_clear_the_unused_vector_bits() -> Result<(), Fault> {
    for (instruction, input, expected) in [
        (0x1e20_4000, 0xdead_beef_8000_0000_u64, 0x8000_0000_u64),
        (0x1e60_4000, 0xfff0_0000_0000_1234, 0xfff0_0000_0000_1234),
        (0x1e20_c000, 0xdead_beef_ff80_1234, 0x7f80_1234),
        (0x1e60_c000, 0xfff0_0000_0000_1234, 0x7ff0_0000_0000_1234),
        (0x1e60_c000, 0x8000_0000_0000_0000, 0),
        (0x1e21_4000, 0xdead_beef_8000_0000, 0),
        (0x1e21_4000, 0xdead_beef_ff80_1234, 0x7f80_1234),
        (0x1e61_4000, 0, 0x8000_0000_0000_0000),
        (0x1e61_4000, 0x7ff0_0000_0000_1234, 0xfff0_0000_0000_1234),
    ] {
        for (source, destination) in [(0, 0), (31, 0), (0, 31)] {
            let op = instruction | (source << 5) | destination;
            let input = u128::from(input) | (u128::from(u64::MAX) << 64);
            assert_eq!(
                vector_instruction(op, input.to_le_bytes())?,
                u128::from(expected).to_le_bytes(),
                "opcode {op:#010x}"
            );
        }
    }
    Ok(())
}

#[test]
fn scalar_float_register_operations_reject_other_families() -> Result<(), Fault> {
    for op in [0x1ee0_4000, 0x1ea0_4000, 0x1ea1_c000, 0x1ee1_c000] {
        assert!(matches!(vector_instruction(op, [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}

#[test]
fn fneg_double_vector_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    for op in [0x6ee0_f800, 0x6ee0_fbe0] {
        let result = vector_instruction(op, [0; 16])?;
        assert_eq!(result, 0x8000_0000_0000_0000_8000_0000_0000_0000_u128.to_le_bytes());
    }
    Ok(())
}

#[test]
fn vector_float_sign_rejects_reserved_lane_shapes() -> Result<(), Fault> {
    for op in [0x0ee0_f800, 0x2ee0_f800, 0x0ef8_f800, 0x6ef8_f800] {
        assert!(matches!(vector_instruction(op, [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}

#[test]
fn vector_float_sign_operations_preserve_payloads_and_clear_unused_lanes() -> Result<(), Fault> {
    let single = [
        [0x0000_0000_u32, 0x0000_0000, 0x8000_0000],
        [0x8000_0000, 0x0000_0000, 0x0000_0000],
        [0x7f80_0000, 0x7f80_0000, 0xff80_0000],
        [0xff80_0000, 0x7f80_0000, 0x7f80_0000],
        [0xffc0_1234, 0x7fc0_1234, 0x7fc0_1234],
        [0xff80_1234, 0x7f80_1234, 0x7f80_1234],
        [0xbf80_0000, 0x3f80_0000, 0x3f80_0000],
        [0x0000_0001, 0x0000_0001, 0x8000_0001],
    ];
    let double = [
        [0x0000_0000_0000_0000_u64, 0x0000_0000_0000_0000, 0x8000_0000_0000_0000],
        [0x8000_0000_0000_0000, 0x0000_0000_0000_0000, 0x0000_0000_0000_0000],
        [0x7ff0_0000_0000_0000, 0x7ff0_0000_0000_0000, 0xfff0_0000_0000_0000],
        [0xfff0_0000_0000_0000, 0x7ff0_0000_0000_0000, 0x7ff0_0000_0000_0000],
        [0xfff8_0000_0000_1234, 0x7ff8_0000_0000_1234, 0x7ff8_0000_0000_1234],
        [0xfff0_0000_0000_1234, 0x7ff0_0000_0000_1234, 0x7ff0_0000_0000_1234],
        [0xbff0_0000_0000_0000, 0x3ff0_0000_0000_0000, 0x3ff0_0000_0000_0000],
        [0x0000_0000_0000_0001, 0x0000_0000_0000_0001, 0x8000_0000_0000_0001],
    ];
    for (op, lanes, result) in [
        (0x0ea0_f800, 2, 1),
        (0x4ea0_f800, 4, 1),
        (0x2ea0_f800, 2, 2),
        (0x6ea0_f800, 4, 2),
    ] {
        for cases in single.chunks(4) {
            let mut input = [0; 16];
            let mut expected = [0; 16];
            for (lane, values) in cases.iter().enumerate() {
                input[lane * 4..lane * 4 + 4].copy_from_slice(&values[0].to_le_bytes());
                if lane < lanes {
                    expected[lane * 4..lane * 4 + 4].copy_from_slice(&values[result].to_le_bytes());
                }
            }
            assert_eq!(vector_instruction(op, input)?, expected, "opcode {op:#010x}");
        }
    }
    for (op, result) in [(0x4ee0_f800, 1), (0x6ee0_f800, 2)] {
        for cases in double.chunks(2) {
            let mut input = [0; 16];
            let mut expected = [0; 16];
            for (lane, values) in cases.iter().enumerate() {
                input[lane * 8..lane * 8 + 8].copy_from_slice(&values[0].to_le_bytes());
                expected[lane * 8..lane * 8 + 8].copy_from_slice(&values[result].to_le_bytes());
            }
            assert_eq!(vector_instruction(op, input)?, expected, "opcode {op:#010x}");
        }
    }
    Ok(())
}
