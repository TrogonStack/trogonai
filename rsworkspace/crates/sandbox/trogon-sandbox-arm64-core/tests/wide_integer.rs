use trogon_sandbox_arm64_core::{Fault, Machine};

fn execute(op: u32, lhs: [u8; 16], rhs: [u8; 16]) -> Result<[u8; 16], Fault> {
    let program = [
        0xd2a0_0600,
        0xd518_1040,
        0x9c00_00c0 | ((op >> 5) & 31),
        0x9c00_0120 | ((op >> 16) & 31),
        op,
        0x1000_0161,
        0x3d80_0020 | (op & 31),
        0xd503_201f,
    ];
    let mut bytes = vec![0_u8; 64];
    bytes[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    bytes[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    bytes[56..60].copy_from_slice(b"ARM\x64");
    for op in program {
        bytes.extend(op.to_le_bytes());
    }
    bytes.extend(lhs);
    bytes.extend(rhs);
    bytes.extend([0xff; 16]);
    let mut machine = Machine::boot(&bytes, 1)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    let mut result = [0_u8; 16];
    for (offset, part) in result.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        part.copy_from_slice(&machine.load(0x4000_1080 + offset as u64 * 8, 8)?.to_le_bytes());
    }
    Ok(result)
}

fn assert_halfword(op: u32, result: u16) -> Result<(), Fault> {
    let lhs = std::array::from_fn(|index| u8::from(index % 2 == 0));
    let expected = std::array::from_fn(|index| result.to_le_bytes()[index % 2]);
    assert_eq!(execute(op, lhs, [0xff; 16])?, expected);
    Ok(())
}

#[test]
fn unsigned_add_wide_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let lhs = 0x8000_0000_0000_0000_ffff_ffff_ffff_ffff_u128;
    let rhs = 0xeeee_ffff_aaaa_bbbb_ffff_ffff_0000_0001_u128;
    assert_eq!(
        u128::from_le_bytes(execute(0x2ea0_1060, lhs.to_le_bytes(), rhs.to_le_bytes())?),
        0x8000_0000_ffff_ffff_0000_0000_0000_0000
    );
    Ok(())
}

#[test]
fn signed_add_wide_extends_the_narrow_source() -> Result<(), Fault> {
    assert_halfword(0x0e24_1066, 0)
}

#[test]
fn unsigned_add_wide_extends_the_narrow_source() -> Result<(), Fault> {
    assert_halfword(0x2e24_1066, 0x100)
}

#[test]
fn signed_subtract_wide_extends_the_narrow_source() -> Result<(), Fault> {
    assert_halfword(0x0e24_3066, 2)
}

#[test]
fn unsigned_subtract_wide_wraps_borrow() -> Result<(), Fault> {
    assert_halfword(0x2e24_3066, 0xff02)
}

#[test]
fn add_and_subtract_wide_cover_widths_halves_modular_results_and_aliases() -> Result<(), Fault> {
    for size in 0..3 {
        let bits = 8_u32 << size;
        let bytes = (bits / 8) as usize;
        let narrow_mask = (1_u64 << bits) - 1;
        let wide_mask = ((1_u128 << (bits * 2)) - 1) as u64;
        let sign = 1_u64 << (bits - 1);
        let narrow_cases = [narrow_mask, sign, 1, 0, 2, sign - 1];
        let wide_cases = [
            0,
            wide_mask,
            1,
            1_u64 << (bits * 2 - 1),
            0x55aa_55aa_55aa_55aa & wide_mask,
        ];
        for upper in [0_u32, 1] {
            for unsigned in [0_u32, 1] {
                for subtract in [0_u32, 1] {
                    for (src, other, dst) in [(3, 0, 0), (0, 2, 0), (31, 30, 31), (30, 31, 31)] {
                        let op = 0x0e20_1000
                            | (size << 22)
                            | (upper << 30)
                            | (unsigned << 29)
                            | (subtract << 13)
                            | (other << 16)
                            | (src << 5)
                            | dst;
                        for rotation in 0..narrow_cases.len() {
                            let mut lhs = [0_u8; 16];
                            let mut rhs = [0_u8; 16];
                            let mut expected = [0_u8; 16];
                            for lane in 0..16 / bytes {
                                let b = narrow_cases[(lane + rotation) % narrow_cases.len()];
                                rhs[lane * bytes..(lane + 1) * bytes].copy_from_slice(&b.to_le_bytes()[..bytes]);
                            }
                            for lane in 0..8 / bytes {
                                let a = wide_cases[(lane + rotation) % wide_cases.len()];
                                let offset = lane * bytes * 2;
                                lhs[offset..offset + bytes * 2].copy_from_slice(&a.to_le_bytes()[..bytes * 2]);
                                let b =
                                    narrow_cases[(upper as usize * (8 / bytes) + lane + rotation) % narrow_cases.len()];
                                let narrow = if unsigned != 0 || b & sign == 0 {
                                    i128::from(b)
                                } else {
                                    i128::from(b) - (1_i128 << bits)
                                };
                                let value = if subtract == 0 {
                                    i128::from(a) + narrow
                                } else {
                                    i128::from(a) - narrow
                                };
                                expected[offset..offset + bytes * 2]
                                    .copy_from_slice(&(value as u64).to_le_bytes()[..bytes * 2]);
                            }
                            assert_eq!(execute(op, lhs, rhs)?, expected, "opcode {op:#010x}");
                        }
                    }
                }
            }
        }
    }
    for op in [0x0ee0_1060, 0x6ee0_3060, 0x5ea0_1060, 0x0e24_2066] {
        assert!(matches!(execute(op, [0; 16], [0; 16]), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}
