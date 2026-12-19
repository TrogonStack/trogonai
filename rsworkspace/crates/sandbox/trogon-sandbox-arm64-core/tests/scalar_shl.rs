use trogon_sandbox_arm64_core::{Fault, Machine};

const PROBE_SHL: u32 = 0x5f78_5508;
const INPUT: u64 = 0x4003_0000;
const CAPTURE: u64 = 0x4005_0000;
const PROBE_SOURCE: u128 = 0xffff_ffff_ffff_ffff_1122_3344_5566_77a5;
const PROBE_RESULT: u128 = 0xa500_0000_0000_0000;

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

fn scalar_shl(shift: u32, rd: u32, rn: u32) -> u32 {
    0x5f00_5400 | ((64 + shift) << 16) | (rn << 5) | rd
}

fn vector_shl(q: u32, imm: u32, rd: u32, rn: u32) -> u32 {
    0x0f00_5400 | (q << 30) | (imm << 16) | (rn << 5) | rd
}

fn reference_scalar_shl(shift: u32, source: u128) -> u128 {
    u128::from((source as u64).wrapping_shl(shift))
}

fn reference_vector_shl(op: u32, source: u128) -> u128 {
    let imm = (op >> 16) & 127;
    let bits = 1u32 << imm.ilog2();
    let shift = imm - bits;
    let mask = (1u128 << bits) - 1;
    let vector_bits = if op & (1 << 30) == 0 { 64 } else { 128 };
    let mut result = 0;
    for offset in (0..vector_bits).step_by(bits as usize) {
        let lane = (source >> offset) & mask;
        result |= ((lane << shift) & mask) << offset;
    }
    result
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
fn probe_scalar_shl_opcode_shifts_d8_by_fifty_six_and_zeros_the_upper_half() -> Result<(), Fault> {
    assert_eq!(scalar_shl(56, 8, 8), PROBE_SHL);
    assert_eq!(
        run_vectors(PROBE_SHL, PROBE_SOURCE, PROBE_SOURCE, 8, 8)?,
        PROBE_RESULT,
        "guest scalar SHL opcode {PROBE_SHL:#010x}"
    );
    Ok(())
}

#[test]
fn scalar_shl_covers_zero_fifty_six_and_sixty_three_with_alias_and_upper_zeroing() -> Result<(), Fault> {
    let poison = u128::from_le_bytes([0xa5; 16]);
    let source = PROBE_SOURCE;
    for shift in [0_u32, 56, 63] {
        for (src, dst) in [(8, 8), (1, 0), (31, 30), (0, 31), (30, 31)] {
            let prior = if src == dst { source } else { poison };
            let op = scalar_shl(shift, dst, src);
            assert_eq!(
                run_vectors(op, source, prior, src, dst)?,
                reference_scalar_shl(shift, source),
                "opcode {op:#010x}"
            );
        }
    }
    Ok(())
}

#[test]
fn reserved_scalar_shl_sizes_remain_undefined() -> Result<(), Fault> {
    for immh in 1_u32..8 {
        for immb in [0_u32, 7] {
            let op = 0x5f00_5400 | ((immh << 3 | immb) << 16) | (1 << 5);
            assert!(
                matches!(
                    run_vectors(op, 1, 2, 1, 0),
                    Err(Fault::Instruction { op: fault, .. }) if fault == op
                ),
                "opcode {op:#010x} must remain undefined"
            );
        }
    }
    Ok(())
}

#[test]
fn unmatched_scalar_shift_families_remain_undefined() -> Result<(), Fault> {
    for op in [
        0x5f78_0508, // SSHR D
        0x7f78_0508, // USHR D
        0x5f78_1508, // SSRA D
        0x5f78_4508, // SRSHR D
        0x7f78_4508, // SRI D
        0x7f78_5508, // SLI D
        0x5f78_7508, // SQSHL D
        0x7f78_6508, // SQSHLU D
        0x7f78_7508, // UQSHL D
        0x5f78_8508, // SQSHRN
        PROBE_SHL ^ (1 << 29),
        PROBE_SHL ^ (1 << 12),
    ] {
        assert!(
            matches!(
                run_vectors(op, 1, 2, 8, 8),
                Err(Fault::Instruction { op: fault, .. }) if fault == op
            ),
            "opcode {op:#010x} must remain undefined"
        );
    }
    Ok(())
}

#[test]
fn nearby_vector_shl_dispatch_keeps_lane_shifts() -> Result<(), Fault> {
    let source = PROBE_SOURCE;
    let poison = u128::MAX;
    for op in [
        vector_shl(0, 15, 0, 1),
        vector_shl(1, 15, 0, 1),
        vector_shl(0, 31, 0, 1),
        vector_shl(1, 63, 0, 1),
        vector_shl(1, 120, 8, 8),
        0x4f78_5508,
    ] {
        let prior = if (op & 31) == ((op >> 5) & 31) { source } else { poison };
        assert_eq!(
            run_vectors(op, source, prior, (op >> 5) & 31, op & 31)?,
            reference_vector_shl(op, source),
            "opcode {op:#010x}"
        );
    }
    assert_ne!(
        run_vectors(0x4f78_5508, source, source, 8, 8)?,
        reference_scalar_shl(56, source),
        "vector 2D SHL must keep the upper lane"
    );
    Ok(())
}

#[test]
fn reserved_vector_two_d_without_q_remains_undefined() -> Result<(), Fault> {
    let op = 0x0f78_5508;
    assert!(matches!(
        run_vectors(op, 1, 2, 8, 8),
        Err(Fault::Instruction { op: fault, .. }) if fault == op
    ));
    Ok(())
}

#[test]
fn scalar_shl_instructions_require_simd_access() -> Result<(), Fault> {
    for op in [PROBE_SHL, scalar_shl(0, 0, 1), scalar_shl(63, 31, 30)] {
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
fn reserved_scalar_shl_encodings_fault_before_the_fpen_gate() -> Result<(), Fault> {
    for op in [0x5f08_5420, 0x5f20_5420, 0x5f38_57c0] {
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

#[test]
fn zero_immediate_scalar_shift_forms_stay_off_the_shl_path() -> Result<(), Fault> {
    let op = 0x5f00_5420;
    assert!(matches!(
        run_vectors(op, 1, 2, 1, 0),
        Err(Fault::Instruction { op: fault, .. }) if fault == op
    ));
    Ok(())
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
#[path = "scalar_shl/host_oracle_tests.rs"]
mod host_oracle_tests;
