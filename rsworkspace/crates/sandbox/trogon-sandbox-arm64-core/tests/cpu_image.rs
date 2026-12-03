#[path = "support/normal.rs"]
mod common;

use trogon_sandbox_arm64_core::{Fault, Machine};

#[path = "cpu_image/features.rs"]
mod features_tests;
#[path = "cpu_image/floating.rs"]
mod floating_tests;
#[path = "cpu_image/integer_simd.rs"]
mod integer_simd_tests;
#[path = "cpu_image/system.rs"]
mod system_tests;

fn image(code: &[u32]) -> Vec<u8> {
    let mut data = vec![0u8; 64];
    data[0..4].copy_from_slice(&0x14000010u32.to_le_bytes());
    data[8..16].copy_from_slice(&0x1000u64.to_le_bytes());
    data[16..24].copy_from_slice(&4096u64.to_le_bytes());
    data[56..60].copy_from_slice(b"ARM\x64");
    for op in code {
        data.extend(op.to_le_bytes());
    }
    data
}

fn vector_instruction(op: u32, input: [u8; 16]) -> Result<[u8; 16], Fault> {
    let program = [
        0xd2a0_0600,
        0xd518_1040,
        0x9c00_00c0 | ((op >> 5) & 31),
        op,
        0x1000_0101,
        0x3d80_0020 | (op & 31),
        0xd53b_4422,
        0xf900_0822,
    ];
    let mut bytes = image(&program);
    bytes.extend(input);
    bytes.extend([0xff; 24]);
    let mut machine = Machine::boot(&bytes, 1)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    let mut result = [0; 16];
    for (offset, part) in result.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        part.copy_from_slice(&machine.load(0x4000_1070 + offset as u64 * 8, 8)?.to_le_bytes());
    }
    assert_eq!(machine.load(0x4000_1080, 8)?, 0, "vector operations must preserve FPSR");
    Ok(result)
}
