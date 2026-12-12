use super::*;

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
