use trogon_sandbox_arm64_core::{Fault, Machine};

fn execute(op: u32, input: u128, fpcr: u64, fpsr: u64) -> Result<(u128, u64), Fault> {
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
        0x3d80_0c60 | (op & 31),
        0xd53b_4424,
        0xf900_2064,
        0xd53b_4404,
        0xf900_2464,
        0xd53b_4204,
        0xf900_2864,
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
    machine.store(0x4000_2000, 8, input as u64)?;
    machine.store(0x4000_2008, 8, (input >> 64) as u64)?;
    machine.store(0x4000_2010, 8, u64::MAX)?;
    machine.store(0x4000_2018, 8, u64::MAX)?;
    machine.store(0x4000_2020, 8, fpcr)?;
    machine.store(0x4000_2028, 8, fpsr)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    assert_eq!(machine.load(0x4000_2048, 8)?, fpcr);
    assert_eq!(machine.load(0x4000_2050, 8)?, 0xa000_0000);
    Ok((
        u128::from(machine.load(0x4000_2030, 8)?) | (u128::from(machine.load(0x4000_2038, 8)?) << 64),
        machine.load(0x4000_2040, 8)?,
    ))
}

#[test]
fn scalar_precision_decodes_the_faulting_guest_encoding() -> Result<(), Fault> {
    assert_eq!(
        execute(0x1e22_c021, u128::from(0xa5a5_a5a5_3f80_0000_u64), 0, 0)?,
        (0x3ff0_0000_0000_0000, 0)
    );
    Ok(())
}

#[test]
fn scalar_precision_converts_normals_zeros_and_infinities() -> Result<(), Fault> {
    for (base, input, expected) in [
        (0x1e22_c000, 0x3f80_0000_u64, 0x3ff0_0000_0000_0000_u128),
        (0x1e22_c000, 0xbf80_0000, 0xbff0_0000_0000_0000),
        (0x1e22_c000, 0x0000_0000, 0x0000_0000_0000_0000),
        (0x1e22_c000, 0x8000_0000, 0x8000_0000_0000_0000),
        (0x1e22_c000, 0x7f80_0000, 0x7ff0_0000_0000_0000),
        (0x1e22_c000, 0xff80_0000, 0xfff0_0000_0000_0000),
        (0x1e22_c000, 0x4049_0fdb, 0x4009_21fb_6000_0000),
        (0x1e62_4000, 0x3ff0_0000_0000_0000, 0x3f80_0000),
        (0x1e62_4000, 0xbff0_0000_0000_0000, 0xbf80_0000),
        (0x1e62_4000, 0x0000_0000_0000_0000, 0x0000_0000),
        (0x1e62_4000, 0x8000_0000_0000_0000, 0x8000_0000),
        (0x1e62_4000, 0x7ff0_0000_0000_0000, 0x7f80_0000),
        (0x1e62_4000, 0xfff0_0000_0000_0000, 0xff80_0000),
        (0x1e62_4000, 0x3810_0000_0000_0000, 0x0080_0000),
        (0x1e62_4000, 0x47ef_ffff_e000_0000, 0x7f7f_ffff),
    ] {
        for (src, dst) in [(1, 0), (0, 0), (31, 0), (0, 31), (31, 31)] {
            let op = base | (src << 5) | dst;
            let source = u128::from(input) | (u128::from(u64::MAX) << 64);
            assert_eq!(
                execute(op, source, 1 << 26, 0x0800_008f)?,
                (expected, 0x0800_008f),
                "opcode {op:#010x}"
            );
        }
    }
    Ok(())
}

#[test]
fn scalar_precision_converts_nan_payloads_and_signaling_inputs() -> Result<(), Fault> {
    for (op, input, expected, flags) in [
        (0x1e22_c020, 0x7fc0_0000, 0x7ff8_0000_0000_0000, 0),
        (0x1e22_c020, 0xffc0_0000, 0xfff8_0000_0000_0000, 0),
        (0x1e22_c020, 0x7f80_0001, 0x7ff8_0000_2000_0000, 1),
        (0x1e22_c020, 0xff80_0123, 0xfff8_0024_6000_0000, 1),
        (0x1e22_c020, 0x7fc1_2345, 0x7ff8_2468_a000_0000, 0),
        (0x1e22_c020, 0xffc5_4321, 0xfff8_a864_2000_0000, 0),
        (0x1e62_4020, 0x7ff8_0000_0000_0000, 0x7fc0_0000, 0),
        (0x1e62_4020, 0xfff8_0000_0000_0000, 0xffc0_0000, 0),
        (0x1e62_4020, 0x7ff0_0000_0000_0001, 0x7fc0_0000, 1),
        (0x1e62_4020, 0xfff0_0000_0000_0123, 0xffc0_0000, 1),
        (0x1e62_4020, 0x7ff8_1234_5678_9abc, 0x7fc0_91a2, 0),
        (0x1e62_4020, 0xfff8_5432_10fe_dcba, 0xffc2_a190, 0),
    ] {
        assert_eq!(execute(op, input, 0, 0x0800_008e)?, (expected, 0x0800_008e | flags));
        let default_nan = if op & (1 << 22) == 0 {
            0x7ff8_0000_0000_0000
        } else {
            0x7fc0_0000
        };
        assert_eq!(
            execute(op, input, 1 << 25, 0x0800_008e)?,
            (default_nan, 0x0800_008e | flags)
        );
    }
    Ok(())
}

#[test]
fn scalar_precision_handles_subnormals_flush_and_rounding() -> Result<(), Fault> {
    for (input, expected) in [
        (0x0000_0001, 0x36a0_0000_0000_0000),
        (0x8000_0001, 0xb6a0_0000_0000_0000),
        (0x007f_ffff, 0x380f_ffff_c000_0000),
        (0x807f_ffff, 0xb80f_ffff_c000_0000),
        (0x0080_0000, 0x3810_0000_0000_0000),
        (0x0080_0001, 0x3810_0000_2000_0000),
    ] {
        assert_eq!(execute(0x1e22_c020, input, 0, 0)?, (expected, 0));
        let subnormal = input & 0x7f80_0000 == 0 && input & 0x007f_ffff != 0;
        let flushed = if input & 0x8000_0000 == 0 {
            0
        } else {
            0x8000_0000_0000_0000
        };
        assert_eq!(
            execute(0x1e22_c020, input, 1 << 24, 0x0800_0008)?,
            (
                if subnormal { flushed } else { expected },
                if subnormal { 0x0800_0088 } else { 0x0800_0008 }
            )
        );
    }
    for (input, expected, flags) in [
        (0x36a0_0000_0000_0000, 0x0000_0001, 0),
        (0x3690_0000_0000_0000, 0x0000_0000, 0x18),
        (0x36a8_0000_0000_0000, 0x0000_0002, 0x18),
        (0x369f_ffff_ffff_ffff, 0x0000_0001, 0x18),
        (0x3800_0000_0000_0000, 0x0040_0000, 0),
        (0x3810_0000_0000_0001, 0x0080_0000, 0x10),
        (0x0000_0000_0000_0001, 0x0000_0000, 0x18),
        (0x8000_0000_0000_0001, 0x8000_0000, 0x18),
        (0x0010_0000_0000_0000, 0x0000_0000, 0x18),
        (0x3ff0_0000_1000_0000, 0x3f80_0000, 0x10),
        (0x3ff0_0000_0800_0000, 0x3f80_0000, 0x10),
        (0x3ff0_0000_1800_0000, 0x3f80_0001, 0x10),
        (0xbff0_0000_1000_0000, 0xbf80_0000, 0x10),
        (0x47ef_ffff_f000_0000, 0x7f80_0000, 0x14),
        (0x47f0_0000_0000_0000, 0x7f80_0000, 0x14),
        (0x7fef_ffff_ffff_ffff, 0x7f80_0000, 0x14),
        (0xffef_ffff_ffff_ffff, 0xff80_0000, 0x14),
        (0x47ef_ffff_dfff_ffff, 0x7f7f_ffff, 0x10),
        (0x380f_ffff_e000_0000, 0x0080_0000, 0x18),
        (0x380f_ffff_f000_0000, 0x0080_0000, 0x18),
    ] {
        assert_eq!(execute(0x1e62_4020, input, 0, 0)?, (expected, flags));
    }
    for (rounding, cases) in [
        (
            1,
            [
                (0x0000_0000_0000_0001, 0x0000_0001, 0x18),
                (0x3690_0000_0000_0000, 0x0000_0001, 0x18),
                (0x3ff0_0000_1000_0000, 0x3f80_0001, 0x10),
                (0x47ef_ffff_f000_0000, 0x7f80_0000, 0x14),
                (0x7fef_ffff_ffff_ffff, 0x7f80_0000, 0x14),
                (0xffef_ffff_ffff_ffff, 0xff7f_ffff, 0x14),
            ],
        ),
        (
            2,
            [
                (0x8000_0000_0000_0001, 0x8000_0001, 0x18),
                (0x380f_ffff_f000_0000, 0x007f_ffff, 0x18),
                (0x3ff0_0000_1800_0000, 0x3f80_0000, 0x10),
                (0x47ef_ffff_f000_0000, 0x7f7f_ffff, 0x10),
                (0x7fef_ffff_ffff_ffff, 0x7f7f_ffff, 0x14),
                (0xffef_ffff_ffff_ffff, 0xff80_0000, 0x14),
            ],
        ),
        (
            3,
            [
                (0x380f_ffff_f000_0000, 0x007f_ffff, 0x18),
                (0x3ff0_0000_1800_0000, 0x3f80_0000, 0x10),
                (0x47ef_ffff_f000_0000, 0x7f7f_ffff, 0x10),
                (0x47f0_0000_0000_0000, 0x7f7f_ffff, 0x14),
                (0x7fef_ffff_ffff_ffff, 0x7f7f_ffff, 0x14),
                (0x36a8_0000_0000_0000, 0x0000_0001, 0x18),
            ],
        ),
    ] {
        for (input, expected, flags) in cases {
            assert_eq!(
                execute(0x1e62_4020, input, rounding << 22, 0)?,
                (expected, flags),
                "rounding {rounding} input {input:#x}"
            );
        }
    }
    for input in [
        0x0000_0000_0000_0001,
        0x36a0_0000_0000_0000,
        0x3800_0000_0000_0000,
        0x0010_0000_0000_0000,
    ] {
        let sign = if input & 0x8000_0000_0000_0000 == 0 {
            0
        } else {
            0x8000_0000
        };
        let flags = if input & 0x7ff0_0000_0000_0000 == 0 && input & 0x000f_ffff_ffff_ffff != 0 {
            0x80
        } else {
            0x08
        };
        assert_eq!(execute(0x1e62_4020, input, 1 << 24, 0)?, (sign, flags));
    }
    Ok(())
}

#[test]
fn reserved_precision_and_half_encodings_remain_instruction_faults() -> Result<(), Fault> {
    for op in [
        0x1e22_4000, // same-precision single FCVT is unallocated
        0x1e62_c000, // same-precision double FCVT is unallocated
        0x1e23_c020, // FCVT Hd, Sn
        0x1e63_c020, // FCVT Hd, Dn
        0x1ee2_4020, // FCVT Sd, Hn
        0x1ee2_c020, // FCVT Dd, Hn
        0x1ea2_c020,
        0x9e22_c020,
        0x3e22_c020,
        0x1ea2_4020,
        0x1ee2_4021,
    ] {
        let mut image = vec![0_u8; 64];
        image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
        image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
        image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
        image[56..60].copy_from_slice(b"ARM\x64");
        for instruction in [0xd2a0_0600_u32, 0xd518_1040, op] {
            image.extend(instruction.to_le_bytes());
        }
        let mut machine = Machine::boot(&image, 1)?;
        machine.instruction()?;
        machine.instruction()?;
        machine.instruction()?;
        assert!(
            matches!(machine.instruction(), Err(Fault::Instruction { op: fault, .. }) if fault == op),
            "opcode {op:#010x}"
        );
    }
    Ok(())
}
