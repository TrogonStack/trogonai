use trogon_sandbox_arm64_core::{Fault, Machine};

fn execute(op: u32, input: [u8; 16]) -> Result<[u8; 16], Fault> {
    let program = [
        0xd2a0_0604,
        0xd518_1044,
        0xd280_13e4,
        0xf2a1_0004,
        0xd51b_4424,
        0xd2a0_f804,
        0xd51b_4404,
        0xd2b4_0004,
        0xd51b_4204,
        0xd284_0003,
        0xf2a8_0003,
        0x3dc0_0460 | (op & 31),
        0x3dc0_0060 | ((op >> 5) & 31),
        op,
        0x3d80_0460 | (op & 31),
        0xd53b_4424,
        0xf900_1064,
        0xd53b_4404,
        0xf900_1464,
        0xd53b_4204,
        0xf900_1864,
    ];
    let mut bytes = vec![0_u8; 64];
    bytes[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    bytes[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    bytes[56..60].copy_from_slice(b"ARM\x64");
    for op in program {
        bytes.extend(op.to_le_bytes());
    }
    let mut machine = Machine::boot(&bytes, 1)?;
    for (index, part) in input.as_chunks::<8>().0.iter().enumerate() {
        let mut word = [0_u8; 8];
        word.copy_from_slice(part);
        machine.store(0x4000_2000 + index as u64 * 8, 8, u64::from_le_bytes(word))?;
    }
    machine.store(0x4000_2010, 8, u64::MAX)?;
    machine.store(0x4000_2018, 8, u64::MAX)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    let mut result = [0_u8; 16];
    for (index, part) in result.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        part.copy_from_slice(&machine.load(0x4000_2010 + index as u64 * 8, 8)?.to_le_bytes());
    }
    assert_eq!(machine.load(0x4000_2020, 8)?, 0x0800_009f, "FPSR must be preserved");
    assert_eq!(machine.load(0x4000_2028, 8)?, 0x07c0_0000, "FPCR must be preserved");
    assert_eq!(machine.load(0x4000_2030, 8)?, 0xa000_0000, "NZCV must be preserved");
    Ok(result)
}

#[test]
fn vector_absolute_value_preserves_signed_minimum_without_saturation() -> Result<(), Fault> {
    let input = 0x0000_0000_0000_0005_8000_0000_0000_0000_u128;
    assert_eq!(execute(0x4ee0_b820, input.to_le_bytes())?, input.to_le_bytes());
    Ok(())
}

#[test]
fn vector_negation_preserves_signed_minimum_without_saturation() -> Result<(), Fault> {
    let input = 0x0000_0000_0000_0005_8000_0000_0000_0000_u128;
    let expected = 0xffff_ffff_ffff_fffb_8000_0000_0000_0000_u128;
    assert_eq!(execute(0x6ee0_b820, input.to_le_bytes())?, expected.to_le_bytes());
    Ok(())
}

#[test]
fn scalar_absolute_value_clears_inactive_bits() -> Result<(), Fault> {
    assert_eq!(u128::from_le_bytes(execute(0x5ee0_b820, u128::MAX.to_le_bytes())?), 1);
    Ok(())
}

#[test]
fn scalar_negation_clears_inactive_bits() -> Result<(), Fault> {
    assert_eq!(
        u128::from_le_bytes(execute(0x7ee0_b820, 1_u128.to_le_bytes())?),
        u128::from(u64::MAX)
    );
    Ok(())
}

#[test]
fn integer_sign_operations_cover_shapes_aliases_boundaries_and_status_preservation() -> Result<(), Fault> {
    for (scalar, q) in [(false, 0_u32), (false, 1), (true, 1)] {
        for size in 0..4 {
            if (scalar && size != 3) || (!scalar && q == 0 && size == 3) {
                continue;
            }
            let bits = 8_u32 << size;
            let bytes = (bits / 8) as usize;
            let sign = 1_u64 << (bits - 1);
            let mask = ((1_u128 << bits) - 1) as u64;
            let cases = [sign, mask, sign - 1, 0, 1, sign + 1];
            let width = if scalar { 8 } else { 8 << q };
            for negate in [0_u32, 1] {
                for (src, dst) in [(1, 0), (0, 0), (31, 0), (0, 31), (31, 31)] {
                    let op = 0x0e20_b800
                        | (u32::from(scalar) << 28)
                        | (q << 30)
                        | (negate << 29)
                        | (size << 22)
                        | (src << 5)
                        | dst;
                    for rotation in 0..cases.len() {
                        let mut input = [0_u8; 16];
                        let mut expected = [0_u8; 16];
                        for offset in (0..16).step_by(bytes) {
                            let raw = cases[(offset / bytes + rotation) % cases.len()];
                            input[offset..offset + bytes].copy_from_slice(&raw.to_le_bytes()[..bytes]);
                            if offset < width {
                                let signed = if raw & sign == 0 {
                                    i128::from(raw)
                                } else {
                                    i128::from(raw) - (1_i128 << bits)
                                };
                                let value = if negate == 0 { signed.abs() } else { -signed };
                                expected[offset..offset + bytes]
                                    .copy_from_slice(&(value as u64).to_le_bytes()[..bytes]);
                            }
                        }
                        assert_eq!(execute(op, input)?, expected, "opcode {op:#010x}");
                    }
                }
            }
        }
    }
    for op in [
        0x0ee0_b820,
        0x2ee0_b820,
        0x5e20_b820,
        0x5e60_b820,
        0x5ea0_b820,
        0x7e20_b820,
        0x7e60_b820,
        0x7ea0_b820,
        0x0e20_7820,
        0x2e20_7820,
    ] {
        assert!(matches!(execute(op, [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}
