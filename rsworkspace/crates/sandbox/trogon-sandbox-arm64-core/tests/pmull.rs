use trogon_sandbox_arm64_core::{Fault, Machine};

const PROBE_PMULL2: u32 = 0x4ef4_e280;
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

fn pmull(upper: u32, size: u32, rd: u32, rn: u32, rm: u32) -> u32 {
    0x0e20_e000 | (upper << 30) | (size << 22) | (rm << 16) | (rn << 5) | rd
}

fn poly64(left: u64, right: u64) -> u128 {
    let mut product = 0_u128;
    for bit in 0..64 {
        if right & (1 << bit) != 0 {
            product ^= u128::from(left) << bit;
        }
    }
    product
}

fn poly8(left: u8, right: u8) -> u16 {
    let mut product = 0_u16;
    for bit in 0..8 {
        if right & (1 << bit) != 0 {
            product ^= u16::from(left) << bit;
        }
    }
    product
}

fn reference_pmull(op: u32, left: u128, right: u128) -> u128 {
    let size = (op >> 22) & 3;
    let offset = if op & (1 << 30) == 0 { 0 } else { 64 };
    if size == 3 {
        let lhs = (left >> offset) as u64;
        let rhs = (right >> offset) as u64;
        poly64(lhs, rhs)
    } else {
        let lhs = (left >> offset).to_le_bytes();
        let rhs = (right >> offset).to_le_bytes();
        let mut result = [0_u8; 16];
        for lane in 0..8 {
            result[lane * 2..lane * 2 + 2].copy_from_slice(&poly8(lhs[lane], rhs[lane]).to_le_bytes());
        }
        u128::from_le_bytes(result)
    }
}

fn input_values(registers: &[(u32, u128)]) -> Vec<(u32, u128)> {
    let mut result: Vec<(u32, u128)> = Vec::new();
    for (register, value) in registers {
        if let Some((_, existing)) = result.iter_mut().find(|(existing, _)| existing == register) {
            assert_eq!(existing, value);
        } else {
            result.push((*register, *value));
        }
    }
    result
}

fn run_vectors(op: u32, inputs: &[(u32, u128)], destination: u32) -> Result<u128, Fault> {
    let inputs = input_values(inputs);
    let mut code = Vec::new();
    enable_simd(&mut code);
    constant(&mut code, 20, INPUT);
    for (slot, (register, _)) in inputs.iter().enumerate() {
        code.push(ldr_q(*register, 20, (slot * 16) as u32));
    }
    code.push(op);
    constant(&mut code, 20, CAPTURE);
    code.push(str_q(destination, 20, 0));
    let mut machine = Machine::boot(&image(&code), 1)?;
    for (slot, (_, value)) in inputs.iter().enumerate() {
        let bytes = value.to_le_bytes();
        for (half, chunk) in bytes.as_chunks::<8>().0.iter().enumerate() {
            machine.store(INPUT + (slot * 16 + half * 8) as u64, 8, u64::from_le_bytes(*chunk))?;
        }
    }
    for _ in 0..=code.len() {
        machine.instruction()?;
    }
    let low = machine.load(CAPTURE, 8)?;
    let high = machine.load(CAPTURE + 8, 8)?;
    Ok(u128::from(low) | (u128::from(high) << 64))
}

fn next_random(state: &mut u32) -> u32 {
    let mut value = *state;
    value ^= value << 13;
    value ^= value >> 17;
    value ^= value << 5;
    *state = value;
    value
}

fn random_vector(state: &mut u32) -> u128 {
    u128::from(next_random(state))
        | (u128::from(next_random(state)) << 32)
        | (u128::from(next_random(state)) << 64)
        | (u128::from(next_random(state)) << 96)
}

fn alias_cases(left: u128, right: u128) -> Vec<(u32, u32, u32, u128, u128, u128)> {
    vec![
        (0, 1, 2, 0, left, right),
        (5, 5, 5, left, left, left),
        (4, 4, 5, left, left, right),
        (4, 5, 4, right, left, right),
        (4, 5, 5, 0, left, left),
        (31, 30, 29, 0, left, right),
        (31, 31, 31, left, left, left),
    ]
}

#[test]
fn probe_pmull2_opcode_multiplies_the_high_doublewords() -> Result<(), Fault> {
    let source = u128::from(0xff_u64) | (u128::from(0x8000_0000_0000_0003_u64) << 64);
    assert_eq!(
        run_vectors(PROBE_PMULL2, &[(0, u128::MAX), (20, source)], 0)?,
        u128::from(5_u64) | (u128::from(1_u64 << 62) << 64),
        "guest PMULL2 opcode {PROBE_PMULL2:#010x}"
    );
    Ok(())
}

#[test]
fn pmull_covers_lower_and_upper_64bit_forms() -> Result<(), Fault> {
    let mut random = 0x1234_5678;
    for upper in [0_u32, 1] {
        for _ in 0..8 {
            let left = random_vector(&mut random);
            let right = random_vector(&mut random);
            let op = pmull(upper, 3, 0, 1, 2);
            assert_eq!(
                run_vectors(op, &[(0, 0), (1, left), (2, right)], 0)?,
                reference_pmull(op, left, right),
                "opcode {op:#010x}"
            );
        }
    }
    Ok(())
}

#[test]
fn pmull_covers_byte_lane_forms() -> Result<(), Fault> {
    let mut random = 0x9e37_79b9;
    for upper in [0_u32, 1] {
        for _ in 0..8 {
            let left = random_vector(&mut random);
            let right = random_vector(&mut random);
            let op = pmull(upper, 0, 0, 1, 2);
            assert_eq!(
                run_vectors(op, &[(0, 0), (1, left), (2, right)], 0)?,
                reference_pmull(op, left, right),
                "opcode {op:#010x}"
            );
        }
    }
    Ok(())
}

#[test]
fn pmull_matches_the_arm_reference_including_overlap() -> Result<(), Fault> {
    let mut random = 7;
    for size in [0_u32, 3] {
        for upper in [0_u32, 1] {
            for _ in 0..4 {
                let left = random_vector(&mut random);
                let right = random_vector(&mut random);
                for (d, n, m, prior, lhs, rhs) in alias_cases(left, right) {
                    let registers = input_values(&[(d, prior), (n, lhs), (m, rhs)]);
                    let op = pmull(upper, size, d, n, m);
                    assert_eq!(
                        run_vectors(op, &registers, d)?,
                        reference_pmull(op, lhs, rhs),
                        "PMULL d {d} n {n} m {m} opcode {op:#010x}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn reserved_pmull_size_encodings_remain_undefined() -> Result<(), Fault> {
    for size in [1_u32, 2] {
        for upper in [0_u32, 1] {
            let op = pmull(upper, size, 0, 1, 2);
            assert!(
                matches!(
                    run_vectors(op, &[(0, 1), (1, 2), (2, 3)], 0),
                    Err(Fault::Instruction { op: fault, .. }) if fault == op
                ),
                "opcode {op:#010x} must remain undefined"
            );
        }
    }
    Ok(())
}

#[test]
fn neighboring_pmull_opcodes_remain_undefined() -> Result<(), Fault> {
    for op in [
        pmull(0, 3, 0, 1, 2) ^ (1 << 29),
        pmull(0, 3, 0, 1, 2) ^ (1 << 21),
        pmull(0, 3, 0, 1, 2) ^ (1 << 10),
        pmull(0, 0, 0, 1, 2) ^ (1 << 12),
        pmull(1, 3, 0, 20, 20) ^ (1 << 29),
    ] {
        assert!(
            matches!(
                run_vectors(op, &[(0, 1), (1, 2), (2, 3), (20, 4)], 0),
                Err(Fault::Instruction { op: fault, .. }) if fault == op
            ),
            "opcode {op:#010x} must remain undefined"
        );
    }
    Ok(())
}

#[test]
fn pmull_instructions_require_simd_access() -> Result<(), Fault> {
    for op in [
        PROBE_PMULL2,
        pmull(0, 3, 0, 1, 2),
        pmull(1, 3, 0, 1, 2),
        pmull(0, 0, 0, 1, 2),
        pmull(1, 0, 0, 1, 2),
    ] {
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
fn reserved_pmull_encodings_fault_before_the_fpen_gate() -> Result<(), Fault> {
    for op in [pmull(0, 1, 0, 1, 2), pmull(1, 2, 0, 1, 2)] {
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
fn isar0_advertises_aes_with_pmull() -> Result<(), Fault> {
    let program = [0x9280_000c, 0xd538_060c, 0xd283_0001, 0xf2a8_0001, 0xf900_002c];
    let mut machine = Machine::boot(&image(&program), 1)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    let value = machine.load(0x4000_1800, 8)?;
    assert_eq!(value, (2 << 20) | (1 << 12) | (1 << 8) | (2 << 4));
    assert_eq!((value >> 4) & 0xf, 2);
    Ok(())
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
#[path = "pmull/host_oracle_tests.rs"]
mod host_oracle_tests;
