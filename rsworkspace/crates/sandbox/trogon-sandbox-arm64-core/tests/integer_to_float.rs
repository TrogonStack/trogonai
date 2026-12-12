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
        0xf940_0060 | ((op >> 5) & 31),
        op,
        0xf900_2460 | ((op >> 5) & 31),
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
    assert_eq!(
        machine.load(0x4000_2048, 8)?,
        if (op >> 5) & 31 == 31 { 0 } else { input }
    );
    Ok((
        u128::from(machine.load(0x4000_2010, 8)?) | (u128::from(machine.load(0x4000_2018, 8)?) << 64),
        machine.load(0x4000_2030, 8)?,
    ))
}

#[test]
fn signed_integer_to_float_public_w_x_s_d_decode_execute() -> Result<(), Fault> {
    for source_width in [0, 1 << 31] {
        assert_eq!(execute(0x1e22_0020 | source_width, u64::MAX, 0, 0)?, (0xbf80_0000, 0));
        assert_eq!(
            execute(0x1e62_0020 | source_width, u64::MAX, 0, 0)?,
            (0xbff0_0000_0000_0000, 0)
        );
    }
    Ok(())
}
#[test]
fn unsigned_integer_to_float_public_w_x_s_d_decode_execute() -> Result<(), Fault> {
    for source_width in [0, 1 << 31] {
        assert_eq!(execute(0x1e23_0020 | source_width, 3, 0, 0)?, (0x4040_0000, 0));
        assert_eq!(
            execute(0x1e63_0020 | source_width, 3, 0, 0)?,
            (0x4008_0000_0000_0000, 0)
        );
    }
    Ok(())
}

#[test]
fn integer_conversion_rounds_halfway_with_sign_and_preserves_status() -> Result<(), Fault> {
    for (precision, input, positive, negative) in [
        (0, (1_u64 << 24) + 1, 0x4b80_0000, 0xcb80_0000),
        (1 << 22, (1_u64 << 53) + 1, 0x4340_0000_0000_0000, 0xc340_0000_0000_0000),
    ] {
        for control in 0..32_u64 {
            let mode = control & 3;
            for (source, expected) in [
                (input, positive + u64::from(mode == 1)),
                (input.wrapping_neg(), negative + u64::from(mode == 2)),
            ] {
                assert_eq!(
                    execute(0x9e22_0020 | precision, source, control << 22, 0x0800_008f)?,
                    (u128::from(expected), 0x0800_009f)
                );
            }
        }
    }
    Ok(())
}

#[test]
fn integer_conversion_zero_register_v31_aliases_and_w_truncation() -> Result<(), Fault> {
    for (base, expected) in [
        (0x1e22_0000, 0xbf80_0000_u64),
        (0x1e62_0000, 0xbff0_0000_0000_0000),
        (0x1e23_0000, 0x4f80_0000),
        (0x1e63_0000, 0x41ef_ffff_ffe0_0000),
    ] {
        for (source, destination) in [(1, 0), (1, 1), (0, 0), (4, 4), (1, 31), (31, 31)] {
            let zero = source == 31;
            let flags = if !zero && base == 0x1e23_0000 { 16 } else { 0 };
            assert_eq!(
                execute(base | (source << 5) | destination, 0x1234_5678_ffff_ffff, 0, 0)?,
                (if zero { 0 } else { u128::from(expected) }, flags)
            );
        }
    }
    for (base, expected, flags) in [
        (0x9e22_0000, 0xbf80_0000_u64, 0),
        (0x9e62_0000, 0xbff0_0000_0000_0000, 0),
        (0x9e23_0000, 0x5f80_0000, 16),
        (0x9e63_0000, 0x43f0_0000_0000_0000, 16),
    ] {
        for (source, destination) in [(1, 1), (0, 0), (4, 4), (1, 31)] {
            assert_eq!(
                execute(base | (source << 5) | destination, u64::MAX, 0, 0)?,
                (u128::from(expected), flags)
            );
        }
    }
    for base in [0x9e22_0000, 0x9e62_0000, 0x9e23_0000, 0x9e63_0000] {
        assert_eq!(
            execute(base | (31 << 5) | 31, u64::MAX, 0x07c0_0000, 0x0800_009f)?,
            (0, 0x0800_009f)
        );
    }
    Ok(())
}
