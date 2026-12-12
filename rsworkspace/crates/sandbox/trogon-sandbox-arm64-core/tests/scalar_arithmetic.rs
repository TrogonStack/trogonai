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
        (144, right),
        (152, u64::MAX),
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
fn scalar_add_public_decode_and_execute() -> Result<(), Fault> {
    assert_eq!(execute(0x1e22_2820, 0x3f80_0000, 0x4000_0000, 0, 0)?, (0x4040_0000, 0));
    assert_eq!(
        execute(0x1e62_2820, 0x3ff0_0000_0000_0000, 0x4000_0000_0000_0000, 0, 0)?,
        (0x4008_0000_0000_0000, 0)
    );
    Ok(())
}
#[test]
fn scalar_subtract_public_decode_and_execute() -> Result<(), Fault> {
    assert_eq!(execute(0x1e22_3820, 0x4040_0000, 0x4000_0000, 0, 0)?, (0x3f80_0000, 0));
    assert_eq!(
        execute(0x1e62_3820, 0x4008_0000_0000_0000, 0x4000_0000_0000_0000, 0, 0)?,
        (0x3ff0_0000_0000_0000, 0)
    );
    Ok(())
}
#[test]
fn scalar_multiply_public_decode_and_execute() -> Result<(), Fault> {
    assert_eq!(execute(0x1e22_0820, 0x4040_0000, 0x4000_0000, 0, 0)?, (0x40c0_0000, 0));
    assert_eq!(
        execute(0x1e62_0820, 0x4008_0000_0000_0000, 0x4000_0000_0000_0000, 0, 0)?,
        (0x4018_0000_0000_0000, 0)
    );
    Ok(())
}
#[test]
fn scalar_divide_public_decode_and_execute() -> Result<(), Fault> {
    assert_eq!(execute(0x1e22_1820, 0x40c0_0000, 0x4000_0000, 0, 0)?, (0x4040_0000, 0));
    assert_eq!(
        execute(0x1e62_1820, 0x4018_0000_0000_0000, 0x4000_0000_0000_0000, 0, 0)?,
        (0x4008_0000_0000_0000, 0)
    );
    Ok(())
}

#[test]
fn arithmetic_aliases_and_v31_clear_inactive_bits_and_preserve_status() -> Result<(), Fault> {
    for (precision, one, two) in [
        (0, 0x3f80_0000, 0x4000_0000),
        (1 << 22, 0x3ff0_0000_0000_0000, 0x4000_0000_0000_0000),
    ] {
        for (operation, expected) in [(0x2800, two), (0x3800, 0), (0x0800, one), (0x1800, one)] {
            for (dst, left, right) in [
                (0, 1, 2),
                (1, 1, 2),
                (2, 1, 2),
                (31, 1, 2),
                (0, 31, 2),
                (0, 1, 31),
                (31, 31, 31),
            ] {
                let op = 0x1e20_0000 | precision | operation | (right << 16) | (left << 5) | dst;
                assert_eq!(
                    execute(op, one, one, 1 << 26, 0x0800_009f)?,
                    (u128::from(expected), 0x0800_009f),
                    "op={op:08x}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn arithmetic_extreme_alignment_cancellation_and_halfway_rounding() -> Result<(), Fault> {
    for (precision, one, half_ulp, largest, next_largest, difference) in [
        (0, 0x3f80_0000, 0x3380_0000, 0x7f7f_ffff, 0x7f7f_fffe, 0x7380_0000),
        (
            1 << 22,
            0x3ff0_0000_0000_0000,
            0x3ca0_0000_0000_0000,
            0x7fef_ffff_ffff_ffff,
            0x7fef_ffff_ffff_fffe,
            0x7ca0_0000_0000_0000,
        ),
    ] {
        let add = 0x1e22_2820 | precision;
        let sub = 0x1e22_3820 | precision;
        assert_eq!(execute(sub, largest, next_largest, 0, 0)?, (difference, 0));
        for mode in 0..4 {
            let control = mode << 22;
            assert_eq!(
                execute(add, one, half_ulp, control, 0)?,
                (u128::from(one + u64::from(mode == 1)), 16)
            );
            let expected = if mode == 1 { largest + 1 } else { largest };
            let flags = if mode == 1 { 20 } else { 16 };
            assert_eq!(execute(add, largest, 1, control, 0)?, (u128::from(expected), flags));
        }
    }
    Ok(())
}

#[test]
fn arithmetic_hardware_nan_infinity_and_before_rounding_tininess_regressions() -> Result<(), Fault> {
    for (op, left, right, fpcr, result, flags) in [
        (0x1e220820, 0x7fffff, 0x3f800001, 0x0, 0x800000_u64, 0x18),
        (0x1e220820, 0x800000, 0x3f7fffff, 0x1000000, 0x0, 0x8),
        (0x1e222820, 0x80800000, 0x800001, 0x1000000, 0x0, 0x8),
        (0x1e223820, 0x800000, 0x800001, 0x1000000, 0x80000000, 0x8),
        (0x1e222820, 0x7fc12345, 0x7f812345, 0x0, 0x7fc12345, 0x1),
        (0x1e223820, 0x7fc12345, 0x7f812345, 0x0, 0x7fc12345, 0x1),
        (0x1e222820, 0x1, 0x7fc12345, 0x1000000, 0x7fc12345, 0x80),
        (0x1e223820, 0x1, 0x7fc12345, 0x1000000, 0x7fc12345, 0x80),
        (0x1e220820, 0x1, 0x7f800000, 0x1000000, 0x7fc00000, 0x81),
        (0x1e220820, 0x1, 0x7f800000, 0x3000000, 0x7fc00000, 0x81),
        (0x1e221820, 0x7f800000, 0x0, 0x0, 0x7f800000, 0x0),
        (0x1e221820, 0x7f800000, 0x0, 0x1000000, 0x7f800000, 0x0),
        (0x1e221820, 0x0, 0x7f800000, 0x0, 0x0, 0x0),
        (0x1e221820, 0x0, 0x7f800000, 0x1000000, 0x0, 0x0),
        (
            0x1e620820,
            0xfffffffffffff,
            0x3ff0000000000001,
            0x0,
            0x10000000000000,
            0x18,
        ),
        (0x1e620820, 0x10000000000000, 0x3fefffffffffffff, 0x1000000, 0x0, 0x8),
        (0x1e622820, 0x8010000000000000, 0x10000000000001, 0x1000000, 0x0, 0x8),
        (
            0x1e623820,
            0x10000000000000,
            0x10000000000001,
            0x1000000,
            0x8000000000000000,
            0x8,
        ),
        (
            0x1e622820,
            0x7ff8000000012345,
            0x7ff0000000012345,
            0x0,
            0x7ff8000000012345,
            0x1,
        ),
        (
            0x1e623820,
            0x7ff8000000012345,
            0x7ff0000000012345,
            0x0,
            0x7ff8000000012345,
            0x1,
        ),
        (0x1e622820, 0x1, 0x7ff8000000012345, 0x1000000, 0x7ff8000000012345, 0x80),
        (0x1e623820, 0x1, 0x7ff8000000012345, 0x1000000, 0x7ff8000000012345, 0x80),
        (0x1e620820, 0x1, 0x7ff0000000000000, 0x1000000, 0x7ff8000000000000, 0x81),
        (0x1e620820, 0x1, 0x7ff0000000000000, 0x3000000, 0x7ff8000000000000, 0x81),
        (0x1e621820, 0x7ff0000000000000, 0x0, 0x0, 0x7ff0000000000000, 0x0),
        (0x1e621820, 0x7ff0000000000000, 0x0, 0x1000000, 0x7ff0000000000000, 0x0),
        (0x1e621820, 0x0, 0x7ff0000000000000, 0x0, 0x0, 0x0),
        (0x1e621820, 0x0, 0x7ff0000000000000, 0x1000000, 0x0, 0x0),
    ] {
        assert_eq!(
            execute(op, left, right, fpcr, 0)?,
            (u128::from(result), flags),
            "op={op:08x} left={left:016x} right={right:016x} fpcr={fpcr:08x}"
        );
        assert_eq!(
            execute(op, left, right, fpcr | (1 << 26), 0x0800_009f)?,
            (u128::from(result), 0x0800_009f)
        );
    }
    Ok(())
}
