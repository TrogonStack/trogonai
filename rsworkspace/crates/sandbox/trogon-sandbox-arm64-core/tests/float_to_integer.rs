use trogon_sandbox_arm64_core::{Fault, Machine};

fn execute(op: u32, input: u64, fpcr: u64, fpsr: u64) -> Result<(u64, u64), Fault> {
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
        0x3dc0_0060 | ((op >> 5) & 31),
        op,
        0xf900_2460 | (op & 31),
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
    let source = if op & (1 << 22) == 0 {
        input | 0xa5a5_a5a5_0000_0000
    } else {
        input
    };
    for (offset, value) in [(0, source), (8, u64::MAX), (32, fpcr), (40, fpsr), (72, u64::MAX)] {
        machine.store(0x4000_2000 + offset, 8, value)?;
    }
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    assert_eq!(machine.load(0x4000_2038, 8)?, fpcr);
    assert_eq!(machine.load(0x4000_2040, 8)?, 0xa000_0000);
    Ok((machine.load(0x4000_2048, 8)?, machine.load(0x4000_2030, 8)?))
}

#[test]
fn float_to_integer_matches_hardware_bits_and_fpsr() -> Result<(), Fault> {
    let cases = [
        (0x1e39_0022, 0x4079_999a, 0, 3, 0x10),
        (0x1e39_0022, 0xc020_0000, 0, 0, 1),
        (0x1e38_0022, 0xc020_0000, 0, 0xffff_fffe, 0x10),
        (0x1e78_0022, 0x7ff8_0000_0000_0001, 0, 0, 1),
        (0x1e78_0022, 0x7ff0_0000_0000_0001, 0, 0, 1),
        (0x9e78_0022, 0x7ff0_0000_0000_0000, 0, 0x7fff_ffff_ffff_ffff, 1),
        (0x9e79_0022, 0xfff0_0000_0000_0000, 0, 0, 1),
        (0x1e78_0022, 0x41e0_0000_0000_0000, 0, 0x7fff_ffff, 1),
        (0x9e78_0022, 0xc3e0_0000_0000_0000, 0, 0x8000_0000_0000_0000, 0),
        (0x9e79_0022, 0x43f0_0000_0000_0000, 0, u64::MAX, 1),
        (0x1e78_0022, 1, 0, 0, 0x10),
        (0x1e78_0022, 1, 1 << 24, 0, 0x80),
        (0x1e38_0022, 1, 0, 0, 0x10),
        (0x1e38_0022, 1, 1 << 24, 0, 0x80),
        (0x1e78_0022, 0x8000_0000_0000_0000, 0, 0, 0),
        (0x1e79_0022, 0xbff8_0000_0000_0000, 0, 0, 1),
        (0x1e78_0022, 0x3ff8_0000_0000_0000, 1 << 22, 1, 0x10),
        (0x1e78_0022, 0x3fe0_0000_0000_0000, 0, 0, 0x10),
        (0x1e78_0022, 0xbfe0_0000_0000_0000, 0, 0, 0x10),
    ];
    for (op, input, fpcr, result, fpsr) in cases {
        assert_eq!(execute(op, input, fpcr, 0)?, (result, fpsr), "{op:#010x} {input:#x}");
    }
    Ok(())
}

#[test]
fn unsigned_conversion_marks_negative_fractions_inexact_after_truncation() -> Result<(), Fault> {
    for (op, input) in [
        (0x1e39_0022, 0xbf00_0000),
        (0x1e79_0022, 0xbfe0_0000_0000_0000),
        (0x9e79_0022, 0xbfe0_0000_0000_0000),
        (0x9e79_0022, 0x8000_0000_0000_0001),
    ] {
        assert_eq!(execute(op, input, 0, 0)?, (0, 0x10));
    }
    Ok(())
}

#[test]
fn float_to_integer_rejects_half_and_reserved_types() -> Result<(), Fault> {
    for op in [0x1eb8_0022, 0x1ef8_0022] {
        assert!(matches!(
            execute(op, 0x3c00, 0, 0),
            Err(Fault::Instruction { op: fault, .. }) if fault == op
        ));
    }
    Ok(())
}
