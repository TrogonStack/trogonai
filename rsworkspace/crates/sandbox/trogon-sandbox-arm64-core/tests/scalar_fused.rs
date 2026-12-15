use trogon_sandbox_arm64_core::{Fault, Machine};

fn execute(op: u32, left: u64, right: u64, addend: u64, fpcr: u64, fpsr: u64) -> Result<(u128, u64), Fault> {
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
        0x3dc0_2860 | ((op >> 10) & 31),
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
    let widen = |bits: u64| {
        if op & (1 << 22) == 0 {
            bits | 0xa5a5_a5a5_0000_0000
        } else {
            bits
        }
    };
    for (offset, value) in [
        (0, widen(left)),
        (8, u64::MAX),
        (16, u64::MAX),
        (24, u64::MAX),
        (32, fpcr),
        (40, fpsr),
        (144, widen(right)),
        (152, u64::MAX),
        (160, widen(addend)),
        (168, u64::MAX),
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
fn fused_multiply_add_matches_hardware_bits_and_fpsr() -> Result<(), Fault> {
    let cases = [
        (
            0x1f42_0c20,
            0x3ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0,
            0x4000_0000_0000_0000,
            0,
        ),
        (
            0x1f42_8c20,
            0x3ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0,
            0,
            0,
        ),
        (
            0x1f42_8c20,
            0x3ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            2 << 22,
            0x8000_0000_0000_0000,
            0,
        ),
        (0x1f42_0c20, 0, 0x3ff0_0000_0000_0000, 0x8000_0000_0000_0000, 0, 0, 0),
        (
            0x1f42_0c20,
            0,
            0x3ff0_0000_0000_0000,
            0x8000_0000_0000_0000,
            2 << 22,
            0x8000_0000_0000_0000,
            0,
        ),
        (
            0x1f42_0c20,
            0x8000_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x8000_0000_0000_0000,
            0,
            0x8000_0000_0000_0000,
            0,
        ),
        (
            0x1f42_0c20,
            0x4000_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0,
            0,
            0x4000_0000_0000_0000,
            0,
        ),
        (
            0x1f42_0c20,
            0xc000_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0,
            0,
            0xc000_0000_0000_0000,
            0,
        ),
        (
            0x1f42_0c20,
            0x7ff0_0000_0000_0001,
            0x3ff0_0000_0000_0000,
            0x7ff8_0000_0000_0002,
            0,
            0x7ff8_0000_0000_0001,
            1,
        ),
        (
            0x1f42_0c20,
            0x7ff8_0000_0000_0011,
            0x7ff8_0000_0000_0022,
            0x7ff8_0000_0000_0033,
            0,
            0x7ff8_0000_0000_0033,
            0,
        ),
        (
            0x1f42_0c20,
            0x7ff0_0000_0000_0011,
            0x3ff0_0000_0000_0000,
            0x7ff8_0000_0000_0033,
            0,
            0x7ff8_0000_0000_0011,
            1,
        ),
        (
            0x1f42_0c20,
            0x7ff0_0000_0000_0001,
            0x7ff8_0000_0000_0001,
            0x7ff8_0000_0000_0002,
            1 << 25,
            0x7ff8_0000_0000_0000,
            1,
        ),
        (
            0x1f42_0c20,
            0,
            0x7ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0,
            0x7ff8_0000_0000_0000,
            1,
        ),
        (
            0x1f42_0c20,
            0,
            0x7ff0_0000_0000_0000,
            0x7ff8_0000_0000_0002,
            0,
            0x7ff8_0000_0000_0000,
            1,
        ),
        (
            0x1f42_0c20,
            0,
            0x7ff0_0000_0000_0000,
            0x7ff0_0000_0000_0001,
            0,
            0x7ff8_0000_0000_0001,
            1,
        ),
        (0x1f02_0c20, 0, 0x7f80_0000, 0x7fc0_0002, 0, 0x7fc0_0000, 1),
        (
            0x1f42_0c20,
            0x7ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0xfff0_0000_0000_0000,
            0,
            0x7ff8_0000_0000_0000,
            1,
        ),
        (
            0x1f42_0c20,
            0x7fef_ffff_ffff_ffff,
            0x4000_0000_0000_0000,
            1,
            0,
            0x7ff0_0000_0000_0000,
            0x14,
        ),
        (0x1f42_0c20, 1, 1, 0x7fef_ffff_ffff_ffff, 0, 0x7fef_ffff_ffff_ffff, 0x10),
        (
            0x1f42_0c20,
            0x0010_0000_0000_0000,
            1,
            0x3ff0_0000_0000_0000,
            0,
            0x3ff0_0000_0000_0000,
            0x10,
        ),
        (
            0x1f42_0c20,
            0x3ff0_0000_0000_0000,
            0x3ca0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0,
            0x3ff0_0000_0000_0000,
            0x10,
        ),
        (
            0x1f42_0c20,
            1,
            0x3ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            1 << 24,
            0x3ff0_0000_0000_0000,
            0x80,
        ),
        (
            0x1f62_0c20,
            0x4000_0000_0000_0000,
            0x4000_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0,
            0xc014_0000_0000_0000,
            0,
        ),
        (
            0x1f62_8c20,
            0x4000_0000_0000_0000,
            0x4000_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0,
            0x4008_0000_0000_0000,
            0,
        ),
        (
            0x1f42_0c20,
            0x3ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            1,
            1 << 22,
            0x3ff0_0000_0000_0001,
            0x10,
        ),
        (
            0x1f42_0c20,
            0x3ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            1,
            2 << 22,
            0x3ff0_0000_0000_0000,
            0x10,
        ),
        (0x1f02_0c20, 0x4040_0000, 0x4000_0000, 0x3f80_0000, 0, 0x40e0_0000, 0),
        (0x1f02_8c20, 0x4040_0000, 0x4000_0000, 0x4040_0000, 0, 0xc040_0000, 0),
        (0x1f02_0c20, 0x7fc0_0011, 0x7fc0_0022, 0x7fc0_0033, 0, 0x7fc0_0033, 0),
        (0x1f02_0c20, 0x7f80_0011, 0x3f80_0000, 0x7fc0_0033, 0, 0x7fc0_0011, 1),
    ];
    for (op, left, right, addend, fpcr, result, fpsr) in cases {
        assert_eq!(execute(op, left, right, addend, fpcr, 0)?, (result, fpsr), "{op:#010x}");
    }
    Ok(())
}

#[test]
fn fused_negates_nan_sign_for_the_selected_operand() -> Result<(), Fault> {
    let one = 0x3ff0_0000_0000_0000;
    for (op, signs) in [
        (0x1f42_0c20, [0, 0, 0]),
        (0x1f42_8c20, [1, 0, 0]),
        (0x1f62_0c20, [1, 0, 1]),
        (0x1f62_8c20, [0, 0, 1]),
    ] {
        for (index, sign) in signs.into_iter().enumerate() {
            for (nan, fpsr) in [(0x7ff8_0000_0000_1111, 0), (0x7ff0_0000_0000_2222, 1)] {
                let mut operands = [one; 3];
                operands[index] = nan;
                let [left, right, addend] = operands;
                let bits = u128::from(nan | 0x0008_0000_0000_0000 | (sign << 63));
                assert_eq!(
                    execute(op, left, right, addend, 0, 0)?,
                    (bits, fpsr),
                    "{op:#010x} operand {index}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn fused_multiply_add_rejects_half_and_reserved_types() -> Result<(), Fault> {
    for op in [0x1f82_0c20, 0x1fc2_0c20] {
        assert!(matches!(
            execute(op, 0x3c00, 0x3c00, 0x3c00, 0, 0),
            Err(Fault::Instruction { op: fault, .. }) if fault == op
        ));
    }
    Ok(())
}
