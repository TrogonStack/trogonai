use trogon_sandbox_arm64_core::{Fault, Machine};

fn execute(op: u32, input: u64, right: u64, fpcr: u64, fpsr: u64) -> Result<(u128, u64), Fault> {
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
        0x3dc0_2460 | ((op >> 16) & 31),
        op,
        0x3d80_1c60 | ((op >> 5) & 31),
        0x3d80_2860 | ((op >> 16) & 31),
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
    let right = if (op >> 5) & 31 == (op >> 16) & 31 {
        input
    } else {
        right
    };
    for (offset, value) in [
        (0, input),
        (8, u64::MAX),
        (16, u64::MAX),
        (24, u64::MAX),
        (32, fpcr),
        (40, fpsr),
        (144, right),
        (152, u64::MAX),
    ] {
        machine.store(0x4000_2000 + offset, 8, value)?;
    }
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    assert_eq!(machine.load(0x4000_2038, 8)?, fpcr);

    assert_eq!(machine.load(0x4000_2070, 8)?, input);
    assert_eq!(machine.load(0x4000_2078, 8)?, u64::MAX);
    assert_eq!(machine.load(0x4000_20a0, 8)?, right);
    assert_eq!(machine.load(0x4000_20a8, 8)?, u64::MAX);
    assert_eq!(machine.load(0x4000_2010, 8)?, u64::MAX);
    assert_eq!(machine.load(0x4000_2018, 8)?, u64::MAX);
    Ok((u128::from(machine.load(0x4000_2040, 8)?), machine.load(0x4000_2030, 8)?))
}

#[test]
fn scalar_compare_all_forms_public_decode_execute() -> Result<(), Fault> {
    for precision in [0, 1 << 22] {
        let one = if precision == 0 {
            0x3f80_0000
        } else {
            0x3ff0_0000_0000_0000
        };
        for signaling in [0, 16] {
            assert_eq!(
                execute(0x1e22_2020 | precision | signaling, one, one, 0, 0x0800_009e)?,
                (0x6000_0000, 0x0800_009e)
            );
            assert_eq!(
                execute(0x1e20_2028 | precision | signaling, one, 0, 0, 0x0800_009e)?,
                (0x2000_0000, 0x0800_009e)
            );
        }
    }
    Ok(())
}

#[test]
fn compare_signed_zeros_nan_exceptions_and_flush_order() -> Result<(), Fault> {
    for (precision, sign, infinity, quiet) in [
        (0, 0x8000_0000, 0x7f80_0000, 0x0040_0000),
        (
            1 << 22,
            0x8000_0000_0000_0000,
            0x7ff0_0000_0000_0000,
            0x0008_0000_0000_0000,
        ),
    ] {
        for mode in 0..32_u64 {
            let control = mode << 22;
            for signal in [0, 16] {
                let op = 0x1e22_2020 | precision | signal;
                assert_eq!(execute(op, sign, 0, control, 0x0800_009f)?, (0x6000_0000, 0x0800_009f));
                for nan in [infinity | quiet | 5, infinity | 3] {
                    let ioc = u64::from(signal != 0 || nan & quiet == 0);
                    assert_eq!(
                        execute(op, nan, 1, control, 0)?,
                        (0x3000_0000, ioc | if control & (1 << 24) != 0 { 128 } else { 0 })
                    );
                    assert_eq!(
                        execute(op, 1, nan, control, 0)?,
                        (0x3000_0000, ioc | if control & (1 << 24) != 0 { 128 } else { 0 })
                    );
                    assert_eq!(
                        execute(0x1e20_2028 | precision | signal, 0, nan, control, 0)?,
                        (0x6000_0000, 0)
                    );
                }
                assert_eq!(execute(op, sign | infinity, infinity, control, 0)?, (0x8000_0000, 0));
                assert_eq!(
                    execute(op, sign | 1, 0, control, 0)?,
                    if control & (1 << 24) == 0 {
                        (0x8000_0000, 0)
                    } else {
                        (0x6000_0000, 128)
                    }
                );
            }
        }
    }
    Ok(())
}

#[test]
fn scalar_compare_rn3_encoding_is_valid_and_compares_selected_register() -> Result<(), Fault> {
    assert_eq!(execute(0x1e22_2060, 0x3f80_0000, 0x4000_0000, 0, 0)?, (0x8000_0000, 0));
    Ok(())
}

#[test]
fn scalar_compare_zero_forms_ignore_encoded_rm_even_when_signaling_nan() -> Result<(), Fault> {
    for (precision, nan) in [(0, 0x7f81_2345), (1 << 22, 0x7ff0_0000_0001_2345)] {
        for signal in [0, 16] {
            for mode in 0..32_u64 {
                assert_eq!(
                    execute(0x1e22_2028 | precision | signal, 0, nan, mode << 22, 0)?,
                    (0x6000_0000, 0)
                );
            }
        }
    }
    Ok(())
}

#[test]
fn scalar_compare_v31_and_aliased_operands_preserve_vectors() -> Result<(), Fault> {
    for (precision, one, two) in [
        (0, 0x3f80_0000, 0x4000_0000),
        (1 << 22, 0x3ff0_0000_0000_0000, 0x4000_0000_0000_0000),
    ] {
        for signal in [0, 16] {
            for (left, right) in [(31, 2), (1, 31)] {
                assert_eq!(
                    execute(
                        0x1e20_2000 | precision | signal | (left << 5) | (right << 16),
                        one,
                        two,
                        0,
                        0
                    )?,
                    (0x8000_0000, 0)
                );
            }
            assert_eq!(
                execute(0x1e3f_23e0 | precision | signal, one, one, 0, 0)?,
                (0x6000_0000, 0)
            );
        }
    }
    Ok(())
}
