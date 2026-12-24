use super::*;

#[test]
fn simd_literal_loads_use_signed_offsets_and_clear_unused_lanes() -> Result<(), Fault> {
    let program = [
        0x14000005, 0x00000041, 0x45000000, 0, 0x4b000000, 0xd2a12000, 0xd2a00603, 0xd5181043, 0x9cffff21, 0x0e1f3c22,
        0x39000002, // LDR Q1, literal; emit byte 15.
        0x5cfffec1, 0x0e0f3c22, 0x39000002, 0x0e1f3c22, 0x39000002, // D1, bytes 7 and 15.
        0x1cfffe21, 0x0e013c22, 0x39000002, 0x0e0f3c22, 0x39000002, // S1, bytes 0 and 7.
    ];
    let mut machine = Machine::boot(&image(&program), 1)?;
    common::enable_normal_memory(&mut machine, false)?;
    for _ in 0..18 {
        machine.instruction()?;
    }
    assert_eq!(machine.take_console(), b"KE\0A\0");
    Ok(())
}

#[test]
fn vector_narrow_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let input = 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00_u128;
    assert_eq!(
        u128::from_le_bytes(vector_instruction(0x0ea1_2823, input.to_le_bytes())?),
        0x5566_7788_ddee_ff00
    );
    Ok(())
}

#[test]
fn vector_narrow_covers_widths_halves_upper_preservation_and_aliases() -> Result<(), Fault> {
    let original = [
        0, 0xff, 1, 0xfe, 2, 0x80, 0x7f, 3, 0xaa, 0x55, 0x81, 0x7e, 4, 0xfd, 0x42, 0x99,
    ];
    for size in 0..3 {
        let bytes = 1_usize << size;
        for upper in [0_u32, 1] {
            for (src, dst) in [(1, 3), (0, 0), (31, 31), (31, 0), (0, 31)] {
                for rotation in 0..16 {
                    let mut input = original;
                    input.rotate_left(rotation);
                    let prior = [0xa5_u8; 16];
                    let old = if src == dst { input } else { prior };
                    let op = 0x0e21_2800 | (size << 22) | (upper << 30) | (src << 5) | dst;
                    let mut expected = [0_u8; 16];
                    if upper != 0 {
                        expected[..8].copy_from_slice(&old[..8]);
                    }
                    for lane in 0..8 / bytes {
                        let offset = upper as usize * 8 + lane * bytes;
                        expected[offset..offset + bytes]
                            .copy_from_slice(&input[lane * bytes * 2..lane * bytes * 2 + bytes]);
                    }
                    assert_eq!(narrow_instruction(op, input, prior)?, expected, "opcode {op:#010x}");
                }
            }
        }
    }
    for op in [0x0ee1_2823, 0x4ee1_2823, 0x2ea1_2823, 0x5ea1_2823] {
        assert!(
            matches!(narrow_instruction(op, [0; 16], [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op)
        );
    }
    Ok(())
}

fn narrow_instruction(op: u32, input: [u8; 16], prior: [u8; 16]) -> Result<[u8; 16], Fault> {
    let program = [
        0xd2a0_0600,
        0xd518_1040,
        0x9c00_00c0 | (op & 31),
        0x9c00_0120 | ((op >> 5) & 31),
        op,
        0x1000_0161,
        0x3d80_0020 | (op & 31),
        0xd503_201f,
    ];
    let mut bytes = image(&program);
    bytes.extend(prior);
    bytes.extend(input);
    bytes.extend([0xff; 16]);
    let mut machine = Machine::boot(&bytes, 1)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    let mut result = [0_u8; 16];
    for (offset, part) in result.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        part.copy_from_slice(&machine.load(0x4000_1080 + offset as u64 * 8, 8)?.to_le_bytes());
    }
    Ok(result)
}

#[test]
fn signed_widening_multiply_add_preserves_negative_products() -> Result<(), Fault> {
    assert_widening_accumulate(0x0e24_8066, 0xffff)
}

#[test]
fn unsigned_widening_multiply_add_preserves_full_products() -> Result<(), Fault> {
    assert_widening_accumulate(0x2e24_8066, 0x01ff)
}

#[test]
fn signed_widening_multiply_subtract_preserves_negative_products() -> Result<(), Fault> {
    assert_widening_accumulate(0x0e24_a066, 3)
}

#[test]
fn unsigned_widening_multiply_subtract_wraps_borrow() -> Result<(), Fault> {
    assert_widening_accumulate(0x2e24_a066, 0xfe03)
}

fn assert_widening_accumulate(op: u32, expected: u16) -> Result<(), Fault> {
    let accumulator = std::array::from_fn(|index| u8::from(index % 2 == 0));
    let expected = std::array::from_fn(|index| expected.to_le_bytes()[index % 2]);
    assert_eq!(
        vector_accumulate_instruction(op, [0xff; 16], [2; 16], accumulator)?,
        expected
    );
    Ok(())
}

#[test]
fn widening_multiply_accumulate_covers_halves_modular_results_and_aliases() -> Result<(), Fault> {
    for size in 0..3 {
        let bits = 8_u32 << size;
        let bytes = (bits / 8) as usize;
        let sign = 1_u64 << (bits - 1);
        let mask = (1_u64 << bits) - 1;
        let cases = [
            (mask, mask),
            (sign, 2),
            (sign, sign),
            (sign - 1, mask),
            (0, mask),
            (2, 3),
        ];
        for upper in [0_u32, 1] {
            for unsigned in [0_u32, 1] {
                for (operation, subtract) in [(0x8000, false), (0xa000, true)] {
                    for (src, other, dst) in [(3, 4, 6), (0, 2, 0), (0, 2, 2), (31, 30, 31), (30, 31, 31)] {
                        let op = 0x0e20_0000
                            | operation
                            | (size << 22)
                            | (upper << 30)
                            | (unsigned << 29)
                            | (other << 16)
                            | (src << 5)
                            | dst;
                        for initial in [0_u8, 0xff] {
                            let accumulator = [initial; 16];
                            let mut lhs = [0_u8; 16];
                            let mut rhs = [0_u8; 16];
                            for lane in 0..16 / bytes {
                                let (a, b) = cases[lane % cases.len()];
                                lhs[lane * bytes..(lane + 1) * bytes].copy_from_slice(&a.to_le_bytes()[..bytes]);
                                rhs[lane * bytes..(lane + 1) * bytes].copy_from_slice(&b.to_le_bytes()[..bytes]);
                            }
                            let prior = if dst == src {
                                lhs
                            } else if dst == other {
                                rhs
                            } else {
                                accumulator
                            };
                            let mut expected = [0_u8; 16];
                            for lane in 0..8 / bytes {
                                let index = upper as usize * (8 / bytes) + lane;
                                let (a, b) = cases[index % cases.len()];
                                let decode = |value: u64| {
                                    if unsigned != 0 || value & sign == 0 {
                                        i128::from(value)
                                    } else {
                                        i128::from(value) - (1_i128 << bits)
                                    }
                                };
                                let product = decode(a) * decode(b);
                                let offset = lane * bytes * 2;
                                let mut raw = [0_u8; 8];
                                raw[..bytes * 2].copy_from_slice(&prior[offset..offset + bytes * 2]);
                                let old = i128::from(u64::from_le_bytes(raw));
                                let value = if subtract { old - product } else { old + product };
                                expected[offset..offset + bytes * 2]
                                    .copy_from_slice(&(value as u64).to_le_bytes()[..bytes * 2]);
                            }
                            assert_eq!(
                                vector_accumulate_instruction(op, lhs, rhs, accumulator)?,
                                expected,
                                "opcode {op:#010x}"
                            );
                        }
                    }
                }
            }
        }
    }
    for op in [0x0ee4_8066, 0x6ee4_a066, 0x5ea4_8066, 0x0e24_9066] {
        assert!(
            matches!(vector_accumulate_instruction(op, [0; 16], [0; 16], [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op)
        );
    }
    Ok(())
}

#[test]
fn widening_multiply_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let lhs = 0xaaaa_bbbb_cccc_dddd_ffff_ffff_8000_0000_u128;
    let rhs = 0xeeee_ffff_aaaa_bbbb_ffff_ffff_0000_0002_u128;
    assert_eq!(
        u128::from_le_bytes(vector_binary_instruction(
            0x2ea5_c0c1,
            lhs.to_le_bytes(),
            rhs.to_le_bytes()
        )?),
        0xffff_fffe_0000_0001_0000_0001_0000_0000
    );
    Ok(())
}

#[test]
fn widening_multiply_covers_signedness_halves_widths_and_aliases() -> Result<(), Fault> {
    for size in 0..3 {
        let bits = 8_u32 << size;
        let bytes = (bits / 8) as usize;
        let sign = 1_u64 << (bits - 1);
        let mask = (1_u64 << bits) - 1;
        let cases = [
            (mask, mask),
            (sign, 2),
            (sign, sign),
            (sign - 1, mask),
            (0, mask),
            (2, 3),
        ];
        for upper in [0_u32, 1] {
            for unsigned in [0_u32, 1] {
                for (src, other, dst) in [(6, 5, 1), (0, 2, 0), (0, 2, 2), (31, 30, 31), (30, 31, 31)] {
                    let op = 0x0e20_c000
                        | (size << 22)
                        | (upper << 30)
                        | (unsigned << 29)
                        | (other << 16)
                        | (src << 5)
                        | dst;
                    for rotation in 0..cases.len() {
                        let mut lhs = [0_u8; 16];
                        let mut rhs = [0_u8; 16];
                        let mut expected = [0_u8; 16];
                        for lane in 0..16 / bytes {
                            let (a, b) = cases[(lane + rotation) % cases.len()];
                            lhs[lane * bytes..(lane + 1) * bytes].copy_from_slice(&a.to_le_bytes()[..bytes]);
                            rhs[lane * bytes..(lane + 1) * bytes].copy_from_slice(&b.to_le_bytes()[..bytes]);
                            if lane / (8 / bytes) == upper as usize {
                                let decode = |value: u64| {
                                    if unsigned != 0 || value & sign == 0 {
                                        i128::from(value)
                                    } else {
                                        i128::from(value) - (1_i128 << bits)
                                    }
                                };
                                let product = ((decode(a) * decode(b)) as u64).to_le_bytes();
                                let offset = lane % (8 / bytes) * bytes * 2;
                                expected[offset..offset + bytes * 2].copy_from_slice(&product[..bytes * 2]);
                            }
                        }
                        assert_eq!(vector_binary_instruction(op, lhs, rhs)?, expected, "opcode {op:#010x}");
                    }
                }
            }
        }
    }
    for op in [0x0ee5_c0c1, 0x6ee5_c0c1, 0x5ea5_c0c1] {
        assert!(
            matches!(vector_binary_instruction(op, [0; 16], [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op)
        );
    }
    Ok(())
}

#[test]
fn vector_multiply_accumulate_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let lhs = 0xeeee_ffff_aaaa_bbbb_0000_0002_ffff_ffff_u128;
    let rhs = 0xaaaa_bbbb_cccc_dddd_8000_0000_ffff_ffff_u128;
    let accumulator = 0x8888_9999_aaaa_bbbb_0000_0003_0000_0002_u128;
    assert_eq!(
        u128::from_le_bytes(vector_accumulate_instruction(
            0x0ea4_9466,
            lhs.to_le_bytes(),
            rhs.to_le_bytes(),
            accumulator.to_le_bytes()
        )?),
        0x0000_0003_0000_0003
    );
    Ok(())
}

#[test]
fn vector_multiply_accumulate_and_subtract_cover_modular_lanes_and_aliases() -> Result<(), Fault> {
    for size in 0..3 {
        let bits = 8_u32 << size;
        let bytes = (bits / 8) as usize;
        let mask = (1_u64 << bits) - 1;
        let sign = 1_u64 << (bits - 1);
        let cases = [
            (mask, mask, mask),
            (sign, 2, 0),
            (mask, 2, 3),
            (0, mask, mask),
            (2, 3, 4),
            (sign - 1, sign, mask),
        ];
        for wide in [0_u32, 1] {
            for subtract in [0_u32, 1] {
                for (src, other, dst) in [(3, 4, 6), (0, 2, 0), (0, 2, 2), (31, 30, 31), (30, 31, 31)] {
                    let op =
                        0x0e20_9400 | (size << 22) | (wide << 30) | (subtract << 29) | (other << 16) | (src << 5) | dst;
                    for rotation in 0..cases.len() {
                        let mut lhs = [0_u8; 16];
                        let mut rhs = [0_u8; 16];
                        let mut accumulator = [0_u8; 16];
                        let mut expected = [0_u8; 16];
                        for lane in 0..16 / bytes {
                            let (a, b, c) = cases[(lane + rotation) % cases.len()];
                            lhs[lane * bytes..(lane + 1) * bytes].copy_from_slice(&a.to_le_bytes()[..bytes]);
                            rhs[lane * bytes..(lane + 1) * bytes].copy_from_slice(&b.to_le_bytes()[..bytes]);
                            accumulator[lane * bytes..(lane + 1) * bytes].copy_from_slice(&c.to_le_bytes()[..bytes]);
                            if lane * bytes < 8 << wide {
                                let prior = if dst == src {
                                    a
                                } else if dst == other {
                                    b
                                } else {
                                    c
                                };
                                let result = if subtract == 0 {
                                    prior.wrapping_add(a * b)
                                } else {
                                    prior.wrapping_sub(a * b)
                                };
                                expected[lane * bytes..(lane + 1) * bytes]
                                    .copy_from_slice(&result.to_le_bytes()[..bytes]);
                            }
                        }
                        assert_eq!(
                            vector_accumulate_instruction(op, lhs, rhs, accumulator)?,
                            expected,
                            "opcode {op:#010x}"
                        );
                    }
                }
            }
        }
    }
    for op in [0x0ee4_9466, 0x4ee4_9466, 0x6ee4_9466, 0x5ea4_9466] {
        assert!(
            matches!(vector_accumulate_instruction(op, [0; 16], [0; 16], [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op)
        );
    }
    Ok(())
}

fn vector_accumulate_instruction(
    op: u32,
    lhs: [u8; 16],
    rhs: [u8; 16],
    accumulator: [u8; 16],
) -> Result<[u8; 16], Fault> {
    let program = [
        0xd2a0_0600,
        0xd518_1040,
        0x9c00_00c0 | (op & 31),
        0x9c00_0120 | ((op >> 5) & 31),
        0x9c00_0180 | ((op >> 16) & 31),
        op,
        0x1000_01c1,
        0x3d80_0020 | (op & 31),
    ];
    let mut bytes = image(&program);
    bytes.extend(accumulator);
    bytes.extend(lhs);
    bytes.extend(rhs);
    bytes.extend([0xff; 16]);
    let mut machine = Machine::boot(&bytes, 1)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    let mut result = [0_u8; 16];
    for (offset, part) in result.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        part.copy_from_slice(&machine.load(0x4000_1090 + offset as u64 * 8, 8)?.to_le_bytes());
    }
    Ok(result)
}

#[test]
fn vector_multiply_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let lhs = 0xaaaa_bbbb_cccc_dddd_8000_0000_ffff_ffff_u128;
    let rhs = 0xeeee_ffff_aaaa_bbbb_0000_0002_ffff_ffff_u128;
    assert_eq!(
        u128::from_le_bytes(vector_binary_instruction(
            0x0ea2_9c00,
            lhs.to_le_bytes(),
            rhs.to_le_bytes()
        )?),
        1
    );
    Ok(())
}

#[test]
fn vector_multiply_covers_lane_widths_modular_results_and_aliases() -> Result<(), Fault> {
    for size in 0..3 {
        let bits = 8_u32 << size;
        let bytes = (bits / 8) as usize;
        let mask = (1_u64 << bits) - 1;
        let sign = 1_u64 << (bits - 1);
        let cases = [(mask, mask), (sign, 2), (mask, 2), (0, mask), (2, 3), (sign - 1, sign)];
        for wide in [0_u32, 1] {
            for (src, other, dst) in [(0, 2, 0), (0, 2, 2), (31, 30, 31), (30, 31, 31)] {
                let op = 0x0e20_9c00 | (size << 22) | (wide << 30) | (other << 16) | (src << 5) | dst;
                for rotation in 0..cases.len() {
                    let mut lhs = [0_u8; 16];
                    let mut rhs = [0_u8; 16];
                    let mut expected = [0_u8; 16];
                    for lane in 0..16 / bytes {
                        let (a, b) = cases[(lane + rotation) % cases.len()];
                        lhs[lane * bytes..(lane + 1) * bytes].copy_from_slice(&a.to_le_bytes()[..bytes]);
                        rhs[lane * bytes..(lane + 1) * bytes].copy_from_slice(&b.to_le_bytes()[..bytes]);
                        if lane * bytes < 8 << wide {
                            expected[lane * bytes..(lane + 1) * bytes].copy_from_slice(&(a * b).to_le_bytes()[..bytes]);
                        }
                    }
                    assert_eq!(vector_binary_instruction(op, lhs, rhs)?, expected, "opcode {op:#010x}");
                }
            }
        }
    }
    for op in [0x0ee2_9c00, 0x4ee2_9c00, 0x2e22_9c00, 0x5ea2_9c00] {
        assert!(
            matches!(vector_binary_instruction(op, [0; 16], [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op)
        );
    }
    Ok(())
}

#[test]
fn widening_add_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let lhs = [0xff_u8; 16];
    let rhs = [1_u8; 16];
    assert_eq!(
        vector_binary_instruction(0x2e20_0040, lhs, rhs)?,
        0x0100_0100_0100_0100_0100_0100_0100_0100_u128.to_le_bytes()
    );
    Ok(())
}

#[test]
fn widening_adds_cover_signedness_halves_sizes_and_aliases() -> Result<(), Fault> {
    for size in 0..3 {
        let bits = 8_u32 << size;
        let bytes = (bits / 8) as usize;
        let sign = 1_u64 << (bits - 1);
        let mask = (1_u64 << bits) - 1;
        let cases = [(mask, 1), (sign, sign), (sign - 1, 1), (0, mask), (2, 3), (mask, mask)];
        for upper in [0_u32, 1] {
            for unsigned in [0_u32, 1] {
                for (src, other, dst) in [(2, 0, 0), (0, 2, 0), (31, 30, 31), (30, 31, 31)] {
                    let op = 0x0e20_0000
                        | (unsigned << 29)
                        | (upper << 30)
                        | (size << 22)
                        | (other << 16)
                        | (src << 5)
                        | dst;
                    for rotation in 0..cases.len() {
                        let mut lhs = [0_u8; 16];
                        let mut rhs = [0_u8; 16];
                        let mut expected = [0_u8; 16];
                        for lane in 0..16 / bytes {
                            let (a, b) = cases[(lane + rotation) % cases.len()];
                            lhs[lane * bytes..(lane + 1) * bytes].copy_from_slice(&a.to_le_bytes()[..bytes]);
                            rhs[lane * bytes..(lane + 1) * bytes].copy_from_slice(&b.to_le_bytes()[..bytes]);
                            if lane / (8 / bytes) == upper as usize {
                                let decode = |value: u64| {
                                    if unsigned == 1 || value & sign == 0 {
                                        i128::from(value)
                                    } else {
                                        i128::from(value) - (1_i128 << bits)
                                    }
                                };
                                let result = ((decode(a) + decode(b)) as u64).to_le_bytes();
                                let offset = (lane % (8 / bytes)) * bytes * 2;
                                expected[offset..offset + bytes * 2].copy_from_slice(&result[..bytes * 2]);
                            }
                        }
                        assert_eq!(vector_binary_instruction(op, lhs, rhs)?, expected, "opcode {op:#010x}");
                    }
                }
            }
        }
    }
    for op in [0x0ee0_0040, 0x6ee0_0040, 0x5e20_0040] {
        assert!(
            matches!(vector_binary_instruction(op, [0; 16], [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op)
        );
    }
    Ok(())
}

#[test]
fn widening_shift_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let input = [
        0, 1, 0x7f, 0x80, 0xff, 2, 3, 4, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x80, 0x90,
    ];
    assert_eq!(
        vector_instruction(0x2f08_a401, input)?,
        [0, 0, 1, 0, 0x7f, 0, 0x80, 0, 0xff, 0, 2, 0, 3, 0, 4, 0]
    );
    Ok(())
}

#[test]
fn widening_shifts_cover_signedness_halves_sizes_shifts_and_aliases() -> Result<(), Fault> {
    let input = [
        0, 1, 0x7f, 0x80, 0xff, 2, 3, 4, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x80, 0x90,
    ];
    for bits in [8_u32, 16, 32] {
        let bytes = (bits / 8) as usize;
        for upper in [0_u32, 1] {
            for unsigned in [0_u32, 1] {
                for shift in 0..bits {
                    for (src, dst) in [(0, 1), (0, 0), (31, 31)] {
                        let op =
                            0x0f00_a400 | (upper << 30) | (unsigned << 29) | ((bits + shift) << 16) | (src << 5) | dst;
                        let mut expected = [0_u8; 16];
                        for lane in 0..8 / bytes {
                            let offset = upper as usize * 8 + lane * bytes;
                            let mut raw = [0_u8; 8];
                            raw[..bytes].copy_from_slice(&input[offset..offset + bytes]);
                            let value = u64::from_le_bytes(raw);
                            let extended = if unsigned == 0 {
                                (((value << (64 - bits)) as i64) >> (64 - bits)) as u64
                            } else {
                                value
                            };
                            let output = (extended << shift).to_le_bytes();
                            expected[lane * bytes * 2..(lane + 1) * bytes * 2].copy_from_slice(&output[..bytes * 2]);
                        }
                        assert_eq!(vector_instruction(op, input)?, expected, "opcode {op:#010x}");
                    }
                }
            }
        }
    }
    for op in [0x0f00_a400, 0x2f07_a400, 0x0f40_a400, 0x6f7f_a400, 0x5f08_a400] {
        assert!(matches!(vector_instruction(op, input), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}

#[test]
fn scalar_duplicate_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let input = 0x8877_6655_4433_2211_ffee_ddcc_bbaa_0099_u128;
    assert_eq!(
        u128::from_le_bytes(vector_instruction(0x5e18_0400, input.to_le_bytes())?),
        0x8877_6655_4433_2211
    );
    Ok(())
}

#[test]
fn scalar_duplicate_selects_each_lane_and_clears_the_remaining_register() -> Result<(), Fault> {
    let input = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba, 0xdc, 0xfe,
    ];
    for size in 0..4 {
        let bytes = 1usize << size;
        for index in 0..16 / bytes {
            let imm5 = (1 << size) | (index << (size + 1));
            for (source, destination) in [(0, 0), (31, 0), (0, 31)] {
                let op = 0x5e00_0400 | ((imm5 as u32) << 16) | (source << 5) | destination;
                let mut expected = [0; 16];
                expected[..bytes].copy_from_slice(&input[index * bytes..(index + 1) * bytes]);
                assert_eq!(vector_instruction(op, input)?, expected, "opcode {op:#010x}");
            }
        }
    }
    for op in [0x5e00_0400, 0x5e10_0400] {
        assert!(matches!(vector_instruction(op, input), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}

#[test]
fn vector_unsigned_maximum_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let lhs = 0xffff_ffff_ffff_ffff_0000_0001_8000_0000_u128;
    let rhs = 0xeeee_eeee_eeee_eeee_ffff_ffff_7fff_ffff_u128;
    let result = vector_binary_instruction(0x2ea2_6402, lhs.to_le_bytes(), rhs.to_le_bytes())?;
    assert_eq!(u128::from_le_bytes(result), 0xffff_ffff_8000_0000);
    Ok(())
}

#[test]
fn vector_integer_minimum_and_maximum_reject_doubleword_lanes() -> Result<(), Fault> {
    for op in [0x4ee2_6402, 0x6ee2_6402, 0x4ee2_6c02, 0x6ee2_6c02] {
        assert!(
            matches!(vector_binary_instruction(op, [0; 16], [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op)
        );
    }
    Ok(())
}

#[test]
fn vector_integer_minimum_and_maximum_observe_signedness_width_and_aliases() -> Result<(), Fault> {
    for size in 0..3 {
        let bits = 8 << size;
        let bytes = bits / 8;
        let sign = 1u64 << (bits - 1);
        let mask = (1u64 << bits) - 1;
        let cases = [
            [sign, sign - 1, sign - 1, sign, sign, sign - 1],
            [mask, 0, 0, mask, mask, 0],
            [0, mask, 0, mask, mask, 0],
            [2, 1, 2, 1, 2, 1],
            [1, 2, 2, 1, 2, 1],
            [mask, mask, mask, mask, mask, mask],
        ];
        for (family, result) in [(0x0e20_6400, 2), (0x0e20_6c00, 3), (0x2e20_6400, 4), (0x2e20_6c00, 5)] {
            for (wide, width) in [(0, 8), (1, 16)] {
                for (lhs_register, rhs_register, destination) in [(0, 2, 2), (0, 2, 0), (31, 30, 31)] {
                    let op =
                        family | (size << 22) | (wide << 30) | (rhs_register << 16) | (lhs_register << 5) | destination;
                    for rotation in 0..cases.len() {
                        let mut lhs = [0; 16];
                        let mut rhs = [0; 16];
                        let mut expected = [0; 16];
                        for offset in (0..16).step_by(bytes) {
                            let values = cases[(offset / bytes + rotation) % cases.len()];
                            lhs[offset..offset + bytes].copy_from_slice(&values[0].to_le_bytes()[..bytes]);
                            rhs[offset..offset + bytes].copy_from_slice(&values[1].to_le_bytes()[..bytes]);
                            if offset < width {
                                expected[offset..offset + bytes]
                                    .copy_from_slice(&values[result].to_le_bytes()[..bytes]);
                            }
                        }
                        assert_eq!(vector_binary_instruction(op, lhs, rhs)?, expected, "opcode {op:#010x}");
                    }
                }
            }
        }
    }
    Ok(())
}

fn vector_binary_instruction(op: u32, lhs: [u8; 16], rhs: [u8; 16]) -> Result<[u8; 16], Fault> {
    let program = [
        0xd2a0_0600,
        0xd518_1040,
        0x9c00_00c0 | ((op >> 5) & 31),
        0x9c00_0120 | ((op >> 16) & 31),
        op,
        0x1000_0161,
        0x3d80_0020 | (op & 31),
        0xd503_201f,
    ];
    let mut bytes = image(&program);
    bytes.extend(lhs);
    bytes.extend(rhs);
    bytes.extend([0xff; 16]);
    let mut machine = Machine::boot(&bytes, 1)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    let mut result = [0; 16];
    for (offset, part) in result.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        part.copy_from_slice(&machine.load(0x4000_1080 + offset as u64 * 8, 8)?.to_le_bytes());
    }
    Ok(result)
}

#[test]
fn vector_byte_population_count_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let input = [
        0, 1, 2, 3, 0x80, 0xff, 0x55, 0xaa, 0x0f, 0xf0, 0x7f, 0xfe, 0x11, 0x81, 0x42, 0x99,
    ];
    let counts = [0, 1, 1, 2, 1, 8, 4, 4, 4, 4, 7, 7, 2, 2, 2, 4];
    for (op, lanes) in [(0x0e20_5800, 8), (0x4e20_5800, 16), (0x4e20_5be0, 16)] {
        let mut expected = counts;
        expected[lanes..].fill(0);
        assert_eq!(vector_instruction(op, input)?, expected, "opcode {op:#010x}");
    }
    Ok(())
}

#[test]
fn vector_byte_population_count_rejects_invalid_sizes() -> Result<(), Fault> {
    for op in [0x0e60_5800, 0x4e60_5800] {
        assert!(matches!(vector_instruction(op, [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}

#[test]
fn scalar_pairwise_add_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let mut input = [0; 16];
    input[..8].copy_from_slice(&2u64.to_le_bytes());
    input[8..].copy_from_slice(&3u64.to_le_bytes());
    let mut expected = [0; 16];
    expected[..8].copy_from_slice(&5u64.to_le_bytes());
    assert_eq!(vector_instruction(0x5ef1_b800, input)?, expected);
    Ok(())
}

#[test]
fn vector_unsigned_pairwise_long_accumulate_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let input = [1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0];
    assert_eq!(
        vector_instruction(0x6ea0_6880, input)?,
        [3, 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0]
    );
    assert!(matches!(
        vector_instruction(0x6ee0_6880, input),
        Err(Fault::Instruction { op, .. }) if op == 0x6ee0_6880
    ));
    Ok(())
}

#[test]
fn vector_reverse_32_byte_swaps_each_word_and_clears_the_unused_half() -> Result<(), Fault> {
    let input = [
        0xfd, 0xec, 0xf8, 0xa2, 0x11, 0x05, 0x49, 0xa6, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
    ];
    let mut narrow = [0; 16];
    narrow[..8].copy_from_slice(&[0xa2, 0xf8, 0xec, 0xfd, 0xa6, 0x49, 0x05, 0x11]);
    assert_eq!(vector_instruction(0x2e20_0800, input)?, narrow);
    assert_eq!(
        vector_instruction(0x6e20_0800, input)?,
        [
            0xa2, 0xf8, 0xec, 0xfd, 0xa6, 0x49, 0x05, 0x11, 0xbb, 0xaa, 0x99, 0x88, 0xff, 0xee, 0xdd, 0xcc,
        ]
    );
    assert_eq!(
        vector_instruction(0x6e60_0800, input)?,
        [
            0xf8, 0xa2, 0xfd, 0xec, 0x49, 0xa6, 0x11, 0x05, 0xaa, 0xbb, 0x88, 0x99, 0xee, 0xff, 0xcc, 0xdd,
        ]
    );
    for op in [0x2ea0_0800, 0x6ea0_0800] {
        assert!(matches!(vector_instruction(op, input), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}

#[test]
fn vector_bitwise_not_inverts_bytes_and_clears_the_unused_half() -> Result<(), Fault> {
    let input = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
    ];
    let mut narrow = input.map(|byte| !byte);
    narrow[8..].fill(0);
    assert_eq!(vector_instruction(0x2e20_5800, input)?, narrow);
    assert_eq!(vector_instruction(0x6e20_5800, input)?, input.map(|byte| !byte));
    Ok(())
}
