#[path = "support/normal.rs"]
mod common;

use trogon_sandbox_arm64_core::{Fault, Machine};

fn prepared(op: u32, base: u64, control: u32) -> Result<(Machine, u64, usize, Vec<u32>), Fault> {
    let first = op & 31;
    let second = (op >> 10) & 31;
    let rn = (op >> 5) & 31;
    let mut program = vec![
        0xd280_0014 | ((base as u32 & 0xffff) << 5),
        0xf2a0_0014 | (((base >> 16) as u32 & 0xffff) << 5),
    ];
    for register in [first, second] {
        if register != 20 {
            program.push(0x9280_0000 | register);
        }
    }
    if rn == 31 {
        program.push(0x9100_029f);
    }
    program.extend([
        0xd2a8_0004,
        0xd518_c004,
        0xd280_0004 | ((control | 1) << 5),
        0xd518_1004,
    ]);
    let setup = program.len() + 1;
    let target = 0x4000_1040 + program.len() as u64 * 4;
    program.push(op);
    let capture = vec![
        0xd283_0001,
        0xf2a8_0001,
        0xf900_0020 | first,
        0xf900_0420 | second,
        0x9100_0003 | (rn << 5),
        0xf900_0823,
    ];
    program.extend(&capture);
    let mut bytes = vec![0_u8; 64];
    bytes[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    bytes[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    bytes[56..60].copy_from_slice(b"ARM\x64");
    for op in program {
        bytes.extend(op.to_le_bytes());
    }
    let mut machine = Machine::boot(&bytes, 1)?;
    common::enable_normal_memory(&mut machine, false)?;
    Ok((machine, target, setup, capture))
}

fn step(machine: &mut Machine, count: usize) -> Result<(), Fault> {
    for _ in 0..count {
        machine.instruction()?;
    }
    Ok(())
}

fn captured(machine: &mut Machine) -> Result<[u64; 3], Fault> {
    Ok([
        machine.load(0x4000_1800, 8)?,
        machine.load(0x4000_1808, 8)?,
        machine.load(0x4000_1810, 8)?,
    ])
}

#[test]
fn signed_word_pair_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let (mut machine, _, setup, capture) = prepared(0x6940_0a88, 0x4000_2000, 0)?;
    machine.store(0x4000_2000, 4, 0x8000_0000)?;
    machine.store(0x4000_2004, 4, 0x7fff_ffff)?;
    step(&mut machine, setup + 1 + capture.len())?;
    assert_eq!(
        captured(&mut machine)?,
        [0xffff_ffff_8000_0000, 0x7fff_ffff, 0x4000_2000]
    );
    Ok(())
}

#[test]
fn signed_word_pairs_cover_scaled_offsets_writeback_sp_zr_and_base_aliases() -> Result<(), Fault> {
    for mode in [1, 2, 3] {
        for immediate in [-64_i32, -1, 0, 1, 63] {
            for rn in [20, 31] {
                for (first, second) in [(8, 2), (31, 2), (8, 31)] {
                    for base in [0x4000_2000_u64, 0x4000_2001] {
                        let op = 0x6840_0000
                            | (mode << 23)
                            | (((immediate as u32) & 127) << 15)
                            | (second << 10)
                            | (rn << 5)
                            | first;
                        let update = base.wrapping_add_signed(i64::from(immediate) * 4);
                        let address = if mode == 1 { base } else { update };
                        let (mut machine, _, setup, capture) = prepared(op, base, 0)?;
                        machine.store(address, 4, 0xffff_ffff)?;
                        machine.store(address + 4, 4, 0x8000_0000)?;
                        step(&mut machine, setup + 1 + capture.len())?;
                        assert_eq!(
                            captured(&mut machine)?,
                            [
                                if first == 31 { 0 } else { u64::MAX },
                                if second == 31 { 0 } else { 0xffff_ffff_8000_0000 },
                                if mode == 2 { base } else { update }
                            ],
                            "opcode {op:#010x}"
                        );
                    }
                }
            }
        }
    }
    for (first, second) in [(20, 2), (8, 20)] {
        let op = 0x6940_0000 | (second << 10) | (20 << 5) | first;
        let (mut machine, _, setup, capture) = prepared(op, 0x4000_2000, 0)?;
        machine.store(0x4000_2000, 4, 0x8000_0000)?;
        machine.store(0x4000_2004, 4, 7)?;
        step(&mut machine, setup + 1 + capture.len())?;
        assert_eq!(
            captured(&mut machine)?,
            [
                0xffff_ffff_8000_0000,
                7,
                if first == 20 { 0xffff_ffff_8000_0000 } else { 7 }
            ]
        );
    }
    Ok(())
}

#[test]
fn signed_pair_second_load_fault_preserves_both_destinations_and_writeback() -> Result<(), Fault> {
    let (mut machine, target, setup, capture) = prepared(0x68c1_0a88, 0x400f_fffc, 0)?;
    machine.store(0x400f_fffc, 4, 0x8000_0000)?;
    step(&mut machine, setup)?;
    assert!(matches!(machine.instruction(), Err(Fault::Address(0x4010_0000))));
    machine.store(target, 4, 0xd503_201f)?;
    step(&mut machine, 1 + capture.len())?;
    assert_eq!(captured(&mut machine)?, [u64::MAX, u64::MAX, 0x400f_fffc]);
    Ok(())
}

#[test]
fn signed_pair_reserved_and_constrained_encodings_fail_before_data_effects() -> Result<(), Fault> {
    for op in [
        0x6900_0a88,
        0x6840_0a88,
        0xe940_0a88,
        0x6940_2288,
        0x69c0_0a94,
        0x69c0_5288,
    ] {
        let (mut machine, target, setup, capture) = prepared(op, 0x4000_2000, 0)?;
        step(&mut machine, setup)?;
        assert!(matches!(machine.instruction(), Err(Fault::Instruction { op: fault, .. }) if fault == op));
        machine.store(target, 4, 0xd503_201f)?;
        step(&mut machine, 1 + capture.len())?;
        let initial = |register| if register == 20 { 0x4000_2000 } else { u64::MAX };
        assert_eq!(
            captured(&mut machine)?,
            [initial(op & 31), initial((op >> 10) & 31), 0x4000_2000]
        );
    }
    Ok(())
}

#[test]
fn signed_pair_alignment_abort_preserves_registers_and_reports_the_access_address() -> Result<(), Fault> {
    let (mut machine, _, setup, mut handler) = prepared(0x69c1_0a88, 0x4000_2001, 2)?;
    handler.extend([0xd538_5204, 0xf900_0c24, 0xd538_6005, 0xf900_1025]);
    for (index, op) in handler.iter().enumerate() {
        machine.store(0x4000_0200 + index as u64 * 4, 4, u64::from(*op))?;
    }
    step(&mut machine, setup + 1 + handler.len())?;
    assert_eq!(captured(&mut machine)?, [u64::MAX, u64::MAX, 0x4000_2001]);
    let esr = machine.load(0x4000_1818, 8)?;
    assert_eq!(esr >> 26, 0x25);
    assert_eq!(esr & 63, 0x21);
    assert_eq!(machine.load(0x4000_1820, 8)?, 0x4000_2009);
    Ok(())
}
