use trogon_sandbox_arm64_core::{Fault, Machine};

fn execute(op: u32, input: u64, right: u64, fpcr: u64, fpsr: u64, nzcv: u64) -> Result<(u128, u64, u64), Fault> {
    let capture = if op & 0x0c00 == 0x0400 { 0 } else { op & 31 };
    let program = [
        0xd2a0_0604,
        0xd518_1044,
        0xd284_0003,
        0xf2a8_0003,
        0xf940_1064,
        0xd51b_4404,
        0xf940_1464,
        0xd51b_4424,
        0xf940_1864,
        0xd51b_4204,
        0x3dc0_0460 | capture,
        0x3dc0_0060 | ((op >> 5) & 31),
        0x3dc0_2460 | ((op >> 16) & 31),
        op,
        0x3d80_0460 | capture,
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
        (48, nzcv),
        (144, right),
        (152, u64::MAX),
    ] {
        machine.store(0x4000_2000 + offset, 8, value)?;
    }
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    assert_eq!(machine.load(0x4000_2038, 8)?, fpcr);

    Ok((
        u128::from(machine.load(0x4000_2010, 8)?) | (u128::from(machine.load(0x4000_2018, 8)?) << 64),
        machine.load(0x4000_2030, 8)?,
        machine.load(0x4000_2040, 8)?,
    ))
}

#[test]
fn fcsel_public_instruction_selects_without_touching_flags() -> Result<(), Fault> {
    assert_eq!(
        execute(0x1e22_0c20, 0x3f80_0000, 0x7f81_2345, 1 << 24, 0, 0x4000_0000)?,
        (0x3f80_0000, 0, 0x4000_0000)
    );
    assert_eq!(
        execute(0x1e62_0c20, 0x3ff0_0000_0000_0000, 0x7ff0_0000_0001_2345, 1 << 24, 0, 0)?,
        (0x7ff0_0000_0001_2345, 0, 0)
    );
    Ok(())
}
#[test]
fn fccmp_public_instruction_compares_only_when_condition_holds() -> Result<(), Fault> {
    assert_eq!(
        execute(0x1e22_0425, 0x3f80_0000, 0x4000_0000, 0, 0, 0x4000_0000)?,
        (u128::MAX, 0, 0x8000_0000)
    );
    assert_eq!(
        execute(0x1e62_0425, 0x7ff0_0000_0001_2345, 1, 1 << 24, 0, 0)?,
        (u128::MAX, 0, 0x5000_0000)
    );
    Ok(())
}
#[test]
fn fccmpe_public_instruction_signals_quiet_nan_only_on_true_condition() -> Result<(), Fault> {
    assert_eq!(
        execute(0x1e22_0435, 0x7fc1_2345, 0, 0, 0, 0x4000_0000)?,
        (u128::MAX, 1, 0x3000_0000)
    );
    assert_eq!(
        execute(0x1e62_0435, 0x7ff8_0000_0001_2345, 1, 1 << 24, 0, 0)?,
        (u128::MAX, 0, 0x5000_0000)
    );
    Ok(())
}

#[test]
fn conditional_select_aliases_v31_and_all_control_bits_preserve_raw_nan_and_flags() -> Result<(), Fault> {
    for (precision, nan) in [(0, 0xff81_2345), (1 << 22, 0xfff0_0000_0001_2345)] {
        for (dst, left, right) in [
            (0, 1, 2),
            (1, 1, 2),
            (2, 1, 2),
            (31, 1, 2),
            (0, 31, 2),
            (0, 1, 31),
            (31, 31, 31),
        ] {
            for control in 0..32_u64 {
                for initial in [0, 0xf000_0000] {
                    let op = 0x1e20_0c00 | precision | (right << 16) | (left << 5) | dst;
                    assert_eq!(
                        execute(op, nan, nan, control << 22, 0x0800_009f, initial)?,
                        (u128::from(nan), 0x0800_009f, initial)
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn conditional_compare_false_path_does_not_unpack_either_operand() -> Result<(), Fault> {
    for (precision, signaling_nan, quiet_nan) in [
        (0, 0x7f81_2345, 0x7fc1_2345),
        (1 << 22, 0x7ff0_0000_0001_2345, 0x7ff8_0000_0001_2345),
    ] {
        for signaling in [0, 16] {
            for immediate in 0..16 {
                for control in 0..32_u64 {
                    for (left, right) in [(signaling_nan, 1), (1, quiet_nan)] {
                        let op = 0x1e22_0420 | precision | signaling | immediate;
                        assert_eq!(
                            execute(op, left, right, control << 22, 0, 0)?,
                            (u128::MAX, 0, u64::from(immediate) << 28)
                        );
                    }
                }
            }
        }
    }
    Ok(())
}
