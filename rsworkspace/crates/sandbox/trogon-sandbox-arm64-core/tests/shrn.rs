use trogon_sandbox_arm64_core::{Fault, Machine};

const PROBE_SHRN: u32 = 0x0f20_8461;
const INPUT: u64 = 0x4003_0000;
const CAPTURE: u64 = 0x4005_0000;

fn image(code: &[u32]) -> Vec<u8> {
    let mut data = vec![0_u8; 64];
    data[0..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    data[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    data[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    data[56..60].copy_from_slice(b"ARM\x64");
    for op in code {
        data.extend(op.to_le_bytes());
    }
    data
}

fn constant(code: &mut Vec<u32>, register: u32, value: u64) {
    for half in 0..4 {
        code.push(
            (if half == 0 { 0xd280_0000 } else { 0xf280_0000 })
                | (half << 21)
                | (((value >> (16 * half)) as u32 & 0xffff) << 5)
                | register,
        );
    }
}

fn enable_simd(code: &mut Vec<u32>) {
    code.extend([0xd2a0_0600 | 21, 0xd518_1040 | 21]);
}

fn ldr_q(rt: u32, rn: u32, offset: u32) -> u32 {
    assert_eq!(offset % 16, 0);
    0x3dc0_0000 | ((offset / 16) << 10) | (rn << 5) | rt
}

fn str_q(rt: u32, rn: u32, offset: u32) -> u32 {
    assert_eq!(offset % 16, 0);
    0x3d80_0000 | ((offset / 16) << 10) | (rn << 5) | rt
}

fn shrn(dest_bits: u32, shift: u32, upper: u32, rd: u32, rn: u32) -> u32 {
    let imm = 2 * dest_bits - shift;
    0x0f00_8400 | (upper << 30) | (imm << 16) | (rn << 5) | rd
}

fn reference_shrn(op: u32, source: u128, prior: u128) -> u128 {
    let imm = (op >> 16) & 127;
    let bits = 1u32 << imm.ilog2();
    let shift = 2 * bits - imm;
    let source_bits = bits * 2;
    let dest_mask = (1u128 << bits) - 1;
    let source_mask = (1u128 << source_bits) - 1;
    let mut narrowed = 0u128;
    for lane in 0..(64 / bits) {
        let value = (source >> (lane * source_bits)) & source_mask;
        narrowed |= ((value >> shift) & dest_mask) << (lane * bits);
    }
    if op & (1 << 30) == 0 {
        narrowed
    } else {
        (prior & u128::from(u64::MAX)) | (narrowed << 64)
    }
}

fn run_vectors(op: u32, source: u128, prior: u128, source_reg: u32, dest_reg: u32) -> Result<u128, Fault> {
    let mut code = Vec::new();
    enable_simd(&mut code);
    constant(&mut code, 20, INPUT);
    if source_reg != dest_reg {
        code.push(ldr_q(dest_reg, 20, 16));
    }
    code.push(ldr_q(source_reg, 20, 0));
    code.push(op);
    constant(&mut code, 20, CAPTURE);
    code.push(str_q(dest_reg, 20, 0));
    let mut machine = Machine::boot(&image(&code), 1)?;
    store_bytes(&mut machine, INPUT, &source.to_le_bytes())?;
    store_bytes(&mut machine, INPUT + 16, &prior.to_le_bytes())?;
    for _ in 0..=code.len() {
        machine.instruction()?;
    }
    let low = machine.load(CAPTURE, 8)?;
    let high = machine.load(CAPTURE + 8, 8)?;
    Ok(u128::from(low) | (u128::from(high) << 64))
}

fn store_bytes(machine: &mut Machine, addr: u64, bytes: &[u8]) -> Result<(), Fault> {
    for (index, chunk) in bytes.as_chunks::<8>().0.iter().enumerate() {
        machine.store(addr + (index * 8) as u64, 8, u64::from_le_bytes(*chunk))?;
    }
    Ok(())
}

#[test]
fn probe_shrn_opcode_narrows_two_doublewords_by_thirty_two() -> Result<(), Fault> {
    let source = 0xaabb_ccdd_eeff_0011_1122_3344_5566_7788_u128;
    assert_eq!(
        run_vectors(PROBE_SHRN, source, u128::MAX, 3, 1)?,
        0xaabb_ccdd_1122_3344,
        "guest SHRN opcode {PROBE_SHRN:#010x}"
    );
    Ok(())
}

#[test]
fn shrn_covers_widths_immediates_halves_overlap_and_aliases() -> Result<(), Fault> {
    let original = 0xaabb_ccdd_eeff_0011_1122_3344_5566_7788_u128;
    let poison = u128::from_le_bytes([0xa5; 16]);
    for dest_bits in [8_u32, 16, 32] {
        for shift in [1, dest_bits] {
            for upper in [0_u32, 1] {
                for (src, dst) in [(3, 1), (0, 0), (31, 31), (31, 0), (0, 31)] {
                    for rotation in 0..8 {
                        let source = original.rotate_left(rotation * 8);
                        let prior = if src == dst { source } else { poison };
                        let op = shrn(dest_bits, shift, upper, dst, src);
                        assert_eq!(
                            run_vectors(op, source, prior, src, dst)?,
                            reference_shrn(op, source, prior),
                            "opcode {op:#010x}"
                        );
                    }
                }
            }
        }
        for shift in 2..dest_bits {
            let op = shrn(dest_bits, shift, 0, 1, 3);
            assert_eq!(
                run_vectors(op, original, poison, 3, 1)?,
                reference_shrn(op, original, poison),
                "opcode {op:#010x}"
            );
        }
    }
    Ok(())
}

#[test]
fn reserved_shrn_size_and_immediate_remain_undefined() -> Result<(), Fault> {
    for op in [0x0f40_8461, 0x0f60_8461, 0x0f70_8461, 0x4f40_8461, 0x4f70_8461] {
        assert!(
            matches!(
                run_vectors(op, 0, 0, 3, 1),
                Err(Fault::Instruction { op: fault, .. }) if fault == op
            ),
            "opcode {op:#010x} must remain undefined"
        );
    }
    Ok(())
}

#[test]
fn rounding_saturating_and_unsigned_narrow_neighbors_remain_undefined() -> Result<(), Fault> {
    for op in [
        PROBE_SHRN ^ (1 << 29),
        0x0f20_8c61,
        0x0f20_9461,
        0x0f20_9c61,
        0x2f20_8461,
        0x2f20_8c61,
        0x2f20_9461,
        0x2f20_9c61,
        0x4f20_8c61,
        0x5f20_8461,
        0x5f20_9461,
    ] {
        assert!(
            matches!(
                run_vectors(op, 1, 2, 3, 1),
                Err(Fault::Instruction { op: fault, .. }) if fault == op
            ),
            "opcode {op:#010x} must remain undefined"
        );
    }
    Ok(())
}

#[test]
fn xtn_narrowing_keeps_the_existing_low_half_behavior() -> Result<(), Fault> {
    let source = 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00_u128;
    assert_eq!(
        run_vectors(0x0ea1_2823, source, u128::MAX, 1, 3)?,
        0x5566_7788_ddee_ff00
    );
    Ok(())
}

#[test]
fn shrn_instructions_require_simd_access() -> Result<(), Fault> {
    for op in [PROBE_SHRN, shrn(32, 32, 1, 1, 3), shrn(8, 1, 0, 0, 0)] {
        let code = [0xd518_1040 | 21, op];
        let mut machine = Machine::boot(&image(&code), 1)?;
        for _ in 0..2 {
            machine.instruction()?;
        }
        machine.instruction()?;
        let snapshot = machine.snapshot();
        let esr = u64::from_le_bytes(snapshot[112..120].try_into().map_err(|_| Fault::Snapshot)?);
        assert_eq!(esr, (7 << 26) | (1 << 25), "opcode {op:#010x}");
    }
    Ok(())
}

#[test]
fn zero_immediate_shift_forms_stay_modified_immediates() -> Result<(), Fault> {
    let prior = u128::from_le_bytes([0xa5; 16]);
    assert_ne!(run_vectors(0x0f00_8461, 0, prior, 3, 1)?, prior);
    Ok(())
}

#[test]
fn reserved_shrn_encodings_fault_before_the_fpen_gate() -> Result<(), Fault> {
    for op in [0x0f40_8461, 0x4f70_8461] {
        let code = [0xd518_1040 | 21, op];
        let mut machine = Machine::boot(&image(&code), 1)?;
        machine.instruction()?;
        machine.instruction()?;
        assert!(
            matches!(machine.instruction(), Err(Fault::Instruction { op: fault, .. }) if fault == op),
            "opcode {op:#010x}"
        );
    }
    Ok(())
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
#[path = "shrn/host_oracle_tests.rs"]
mod host_oracle_tests;
