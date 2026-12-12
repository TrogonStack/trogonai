use trogon_sandbox_arm64_core::{Fault, Machine};

fn execute(op: u32, input: u64, fpcr: u64, fpsr: u64) -> Result<(u128, u64), Fault> {
    let program = [
        0xd2a0_0604,
        0xd518_1044,
        0xd284_0003,
        0xf2a8_0003,
        0xf940_1064,
        0xd51b_4404,
        0xf940_1464,
        0xd51b_4424,
        0xd2b4_0004,
        0xd51b_4204,
        0x3dc0_0460 | (op & 31),
        0x3dc0_0060 | ((op >> 5) & 31),
        op,
        0x3d80_0460 | (op & 31),
        0xd53b_4424,
        0xf900_1864,
        0xd53b_4404,
        0xf900_1c64,
        0xd53b_4204,
        0xf900_2064,
    ];
    let mut image = vec![0_u8; 64];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    for instruction in program {
        image.extend(instruction.to_le_bytes());
    }
    let mut machine = Machine::boot(&image, 1)?;
    let input = if op & (1 << 22) == 0 {
        input | 0xa5a5_a5a5_0000_0000
    } else {
        input
    };
    for (offset, value) in [
        (0, input),
        (8, u64::MAX),
        (16, u64::MAX),
        (24, u64::MAX),
        (32, fpcr),
        (40, fpsr),
    ] {
        machine.store(0x4000_2000 + offset, 8, value)?;
    }
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    assert_eq!(machine.load(0x4000_2038, 8)?, fpcr);
    assert_eq!(machine.load(0x4000_2040, 8)?, 0xa000_0000);
    Ok((
        u128::from(machine.load(0x4000_2010, 8)?) | (u128::from(machine.load(0x4000_2018, 8)?) << 64),
        machine.load(0x4000_2030, 8)?,
    ))
}

#[test]
fn scalar_sqrt_exact_results_aliases_and_inactive_bits() -> Result<(), Fault> {
    for (base, input, expected) in [
        (0x1e21_c000, 0x4080_0000, 0x4000_0000),
        (0x1e61_c000, 0x4010_0000_0000_0000, 0x4000_0000_0000_0000),
    ] {
        for (src, dst) in [(1, 0), (0, 0), (31, 0), (0, 31), (31, 31)] {
            let op = base | (src << 5) | dst;
            assert_eq!(execute(op, input, 1 << 26, 0x0800_008f)?, (expected, 0x0800_008f));
        }
    }
    Ok(())
}

#[test]
fn scalar_sqrt_rounding_uses_exact_remainder_and_preserves_sticky_status() -> Result<(), Fault> {
    for (base, input, results) in [
        (
            0x1e21_c020,
            0x4000_0000,
            [0x3fb5_04f3, 0x3fb5_04f4, 0x3fb5_04f3, 0x3fb5_04f3],
        ),
        (
            0x1e61_c020,
            0x4000_0000_0000_0000,
            [
                0x3ff6_a09e_667f_3bcd,
                0x3ff6_a09e_667f_3bcd,
                0x3ff6_a09e_667f_3bcc,
                0x3ff6_a09e_667f_3bcc,
            ],
        ),
    ] {
        for (rounding, result) in results.into_iter().enumerate() {
            assert_eq!(
                execute(base, input, (rounding as u64) << 22, 0x0800_008f)?,
                (result, 0x0800_009f)
            );
        }
    }
    Ok(())
}

#[test]
fn scalar_sqrt_preserves_signed_zero_and_positive_infinity() -> Result<(), Fault> {
    for (op, sign, infinity) in [
        (0x1e21_c020, 0x8000_0000, 0x7f80_0000),
        (0x1e61_c020, 0x8000_0000_0000_0000, 0x7ff0_0000_0000_0000),
    ] {
        for input in [0, sign, infinity] {
            assert_eq!(execute(op, input, 0, 0x0800_009f)?, (u128::from(input), 0x0800_009f));
        }
    }
    Ok(())
}

#[test]
fn scalar_sqrt_nan_payloads_and_negative_invalid_inputs() -> Result<(), Fault> {
    for (op, sign, infinity, quiet, payload) in [
        (0x1e21_c020, 0x8000_0000, 0x7f80_0000, 0x0040_0000, 0x1234),
        (
            0x1e61_c020,
            0x8000_0000_0000_0000,
            0x7ff0_0000_0000_0000,
            0x0008_0000_0000_0000,
            0x1234,
        ),
    ] {
        let default_nan = infinity | quiet;
        for negative in [0, sign] {
            for signaling in [false, true] {
                let input = negative | infinity | payload | if signaling { 0 } else { quiet };
                for dn in [false, true] {
                    let expected = if dn { default_nan } else { input | quiet };
                    let flags = 0x0800_008e | u64::from(signaling);
                    assert_eq!(
                        execute(op, input, u64::from(dn) << 25, 0x0800_008e)?,
                        (u128::from(expected), flags)
                    );
                }
            }
        }
        for input in [sign | infinity, sign | (infinity >> 1), sign | 1] {
            assert_eq!(
                execute(op, input, 0, 0x0800_008e)?,
                (u128::from(default_nan), 0x0800_008f)
            );
        }
    }
    Ok(())
}

#[test]
fn scalar_sqrt_flushes_subnormal_before_negative_classification_and_handles_odd_exponents() -> Result<(), Fault> {
    for (op, sign, unflushed, flags) in [
        (0x1e21_c020, 0x8000_0000, 0x1a35_04f3, 0x10),
        (0x1e61_c020, 0x8000_0000_0000_0000, 0x1e60_0000_0000_0000, 0),
    ] {
        assert_eq!(execute(op, 1, 0, 0)?, (unflushed, flags));
        for negative in [0, sign] {
            assert_eq!(
                execute(op, negative | 1, 1 << 24, 0x0800_0008)?,
                (u128::from(negative), 0x0800_0088)
            );
        }
    }
    Ok(())
}
