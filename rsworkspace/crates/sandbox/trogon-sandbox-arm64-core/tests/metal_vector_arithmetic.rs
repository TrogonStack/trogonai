use trogon_sandbox_arm64_core::{Fault, Machine};

const SCVTF: u32 = 0x4e21_da73;
const UCVTF: u32 = SCVTF | (1 << 29);
const FMUL: u32 = 0x6e26_de73;
const FABD: u32 = 0x7ea2_d462;
const Q: u32 = 1 << 30;
const DOUBLE: u32 = 1 << 22;
const DATA: u64 = 0x4000_2000;

fn boot(code: &[u32]) -> Result<Machine, Fault> {
    let mut image = vec![0; 64];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    for op in code {
        image.extend(op.to_le_bytes());
    }
    Machine::boot(&image, 1)
}

fn run(op: u32, lhs: u128, rhs: u128, fpcr: u64, fpsr: u64) -> Result<(u128, u64), Fault> {
    let code = [
        0xd2a0_0604,
        0xd518_1044,
        0xd284_0003,
        0xf2a8_0003,
        0xf940_1064,
        0xd51b_4404,
        0xf940_1464,
        0xd51b_4424,
        0x3dc0_0060 | ((op >> 5) & 31),
        0x3dc0_0460 | ((op >> 16) & 31),
        op,
        0x3d80_0c60 | (op & 31),
        0xd53b_4424,
        0xf900_2064,
        0xd53b_4404,
        0xf900_2464,
    ];
    let mut machine = boot(&code)?;
    for (i, value) in [
        lhs as u64,
        (lhs >> 64) as u64,
        rhs as u64,
        (rhs >> 64) as u64,
        fpcr,
        fpsr,
    ]
    .into_iter()
    .enumerate()
    {
        machine.store(DATA + 8 * i as u64, 8, value)?;
    }
    for _ in 0..=code.len() {
        machine.instruction()?;
    }
    assert_eq!(machine.load(DATA + 72, 8)?, fpcr);
    let result = u128::from(machine.load(DATA + 48, 8)?) | (u128::from(machine.load(DATA + 56, 8)?) << 64);
    Ok((result, machine.load(DATA + 64, 8)?))
}

fn lanes(words: [u32; 4]) -> u128 {
    words
        .into_iter()
        .rev()
        .fold(0, |acc, word| (acc << 32) | u128::from(word))
}

#[test]
fn metal_scvtf_converts_all_four_signed_lanes_in_place() -> Result<(), Fault> {
    let input = lanes([-8_i32 as u32, 0, 3, 10]);
    let expected = lanes([-8.0_f32, 0.0, 3.0, 10.0].map(f32::to_bits));
    assert_eq!(run(SCVTF, input, 0, 0, 0)?, (expected, 0));
    Ok(())
}

#[test]
fn metal_fmul_scales_all_four_lanes_in_place() -> Result<(), Fault> {
    let input = lanes([-8.0_f32, 0.0, 3.0, 10.0].map(f32::to_bits));
    let expected = lanes([-2.0_f32, 0.0, 0.75, 2.5].map(f32::to_bits));
    assert_eq!(run(FMUL, input, lanes([0.25_f32.to_bits(); 4]), 0, 0)?, (expected, 0));
    Ok(())
}

#[test]
fn short_vectors_clear_high_bits_and_ignore_inactive_exceptions() -> Result<(), Fault> {
    let input = lanes([u32::MAX, 2, u32::MAX, u32::MAX]);
    assert_eq!(run(SCVTF & !Q, input, 0, 0, 0)?, (0x4000_0000_bf80_0000, 0));
    assert_eq!(run(UCVTF & !Q, input, 0, 0, 0)?, (0x4000_0000_4f80_0000, 16));
    let values = lanes([0x3f80_0000, 0xc000_0000, 0x7f80_0000, 0x7f80_0000]);
    assert_eq!(
        run(FMUL & !Q, values, 0x4000_0000_4000_0000, 0, 0)?,
        (0xc080_0000_4000_0000, 0)
    );
    Ok(())
}

#[test]
fn double_vectors_preserve_distinct_lanes_and_signedness() -> Result<(), Fault> {
    let input = (2_u128 << 64) | u128::from(u64::MAX);
    let two = u128::from(2.0_f64.to_bits()) << 64;
    let signed = two | u128::from((-1.0_f64).to_bits());
    assert_eq!(run(SCVTF | DOUBLE, input, 0, 0, 0)?, (signed, 0));
    assert_eq!(run(UCVTF | DOUBLE, input, 0, 0, 0)?, (two | 0x43f0_0000_0000_0000, 16));
    let squared = 0x4010_0000_0000_0000_3ff0_0000_0000_0000;
    assert_eq!(run(FMUL | DOUBLE, signed, signed, 0, 0)?, (squared, 0));
    Ok(())
}

#[test]
fn vector_rounding_accumulates_lane_exceptions_and_preserves_sticky_flags() -> Result<(), Fault> {
    let halfway = lanes([16_777_217, 0, 0, 0]);
    let near_one = lanes([0x3f80_0001, 0x7f80_0000, 0, 0]);
    for (mode, increment) in [(0, 0), (1 << 22, 1), (2 << 22, 0), (3 << 22, 0)] {
        assert_eq!(run(UCVTF, halfway, 0, mode, 2)?, (0x4b80_0000 + increment, 0x12));
        assert_eq!(
            run(FMUL, near_one, 0x3f80_0001, mode, 2)?,
            (0x7fc0_0000_3f80_0002 + increment, 0x13)
        );
    }
    Ok(())
}

#[test]
fn metal_scalar_fabd_takes_absolute_difference_and_clears_upper_bits() -> Result<(), Fault> {
    for (op, low, high, expected) in [
        (FABD, 0xbf80_0000_u128, 0x4000_0000_u128, 0x4040_0000_u128),
        (
            FABD | DOUBLE,
            0xbff0_0000_0000_0000,
            0x4000_0000_0000_0000,
            0x4008_0000_0000_0000,
        ),
    ] {
        for (a, b) in [(low, high), (high, low)] {
            assert_eq!(run(op, a, b | (u128::MAX << 64), 0, 2)?, (expected, 2));
        }
    }
    Ok(())
}

#[test]
fn single_doubleword_vector_shapes_are_reserved() {
    for op in [SCVTF, UCVTF, FMUL].map(|base| (base | DOUBLE) & !Q) {
        assert!(matches!(run(op, 0, 0, 0, 0), Err(Fault::Instruction { op: bad, .. }) if bad == op));
    }
}
