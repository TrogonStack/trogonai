use trogon_std::env::{ReadEnv, SystemEnv};

use trogon_sandbox_arm64_core::{Fault, Machine};

const DATA: u64 = 0x4000_2000;
const VECTOR_GUARD: u128 = 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00;

fn prepared(op: u32, fpcr: u64, fpsr: u64, nzcv: u64) -> Result<(Machine, usize), Fault> {
    let setup = [
        0xd2a0_0604,
        0xd518_1044,
        0xd284_0003,
        0xf2a8_0003,
        0xf940_1064,
        0xd51b_4404,
        0xf940_1464,
        0xd51b_4424,
        0xf940_3c64,
        0xd51b_4204,
        0x3dc0_0460 | (op & 31),
        0x3dc0_0061,
        0xd282_4680,
        0xd295_79a1,
    ];
    let tail = [
        op,
        0x3d80_0c60 | (op & 31),
        0x3d80_1061,
        0xd53b_4424,
        0xf900_2864,
        0xd53b_4404,
        0xf900_2c64,
        0xd53b_4204,
        0xf900_3064,
        0xf900_3460,
        0xf900_3861,
    ];
    let mut image = vec![0; 64];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    for instruction in setup.into_iter().chain(tail) {
        image.extend(instruction.to_le_bytes());
    }
    let mut machine = Machine::boot(&image, 1)?;
    for (offset, value) in [
        (0, VECTOR_GUARD as u64),
        (8, (VECTOR_GUARD >> 64) as u64),
        (16, u64::MAX),
        (24, u64::MAX),
        (32, fpcr),
        (40, fpsr),
        (120, nzcv),
    ] {
        machine.store(DATA + offset, 8, value)?;
    }
    Ok((machine, setup.len() + 1))
}

fn execute_record(op: u32, fpcr: u64, fpsr: u64, nzcv: u64) -> Result<[u64; 9], Fault> {
    let (mut machine, setup) = prepared(op, fpcr, fpsr, nzcv)?;
    for _ in 0..setup + 11 {
        machine.instruction()?;
    }
    let mut record = [0; 9];
    for (field, offset) in [48, 56, 80, 88, 96, 64, 72, 104, 112].into_iter().enumerate() {
        record[field] = machine.load(DATA + offset, 8)?;
    }
    Ok(record)
}

fn execute(op: u32, fpcr: u64, fpsr: u64, nzcv: u64) -> Result<u128, Fault> {
    let record = execute_record(op, fpcr, fpsr, nzcv)?;
    assert_eq!(record[2], fpsr);
    assert_eq!(record[3], fpcr);
    assert_eq!(record[4], nzcv);
    assert_eq!(record[5], VECTOR_GUARD as u64);
    assert_eq!(record[6], (VECTOR_GUARD >> 64) as u64);
    assert_eq!(record[7], 0x1234);
    assert_eq!(record[8], 0xabcd);
    Ok(u128::from(record[0]) | (u128::from(record[1]) << 64))
}

fn expected(imm: u8, double: bool) -> u128 {
    let exponent = i32::from((imm >> 4) & 3) + if imm & 64 == 0 { 1 } else { -3 };
    let magnitude = f64::from(16 + (imm & 15)) * 2_f64.powi(exponent - 4);
    let value = if imm & 128 == 0 { magnitude } else { -magnitude };
    if double {
        u128::from(value.to_bits())
    } else {
        u128::from((value as f32).to_bits())
    }
}

#[test]
fn baseline_fmov_s0_one_executes_through_public_machine() -> Result<(), Fault> {
    assert_eq!(execute(0x1e2e_1000, 0, 0, 0xa000_0000)?, 0x3f80_0000);
    Ok(())
}

#[test]
fn vector_fmov_metal_quarter_fills_four_single_precision_lanes() -> Result<(), Fault> {
    let value = execute(0x4f02_f606, 0, 0, 0xa000_0000)?;
    assert_eq!(value, 0x3e80_0000_3e80_0000_3e80_0000_3e80_0000);
    Ok(())
}

#[test]
fn vector_fmov_expands_every_immediate_and_clears_unused_lanes() -> Result<(), Fault> {
    for imm in 0..=255_u8 {
        let encoded = (u32::from(imm >> 5) << 16) | (u32::from(imm & 31) << 5);
        let single = expected(imm, false);
        let pair = single | (single << 32);
        let double = expected(imm, true);
        for (base, value) in [
            (0x0f00_f41f, pair),
            (0x4f00_f41f, pair | (pair << 64)),
            (0x6f00_f41f, double | (double << 64)),
        ] {
            let op = base | encoded;
            assert_eq!(
                execute(op, 0x00c0_0000, 0x0800_009f, 0xa000_0000)?,
                value,
                "op={op:08x}"
            );
        }
    }
    Ok(())
}

#[test]
fn vector_fmov_rejects_reserved_single_doubleword_and_unsupported_half_precision() {
    for op in [0x2f00_f400, 0x0f00_fc00, 0x4f00_fc00, 0x6f00_fc00] {
        assert!(matches!(execute(op, 0, 0, 0), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
}

#[test]
fn every_immediate_expands_exactly_for_s_d_and_v31_clearing_upper_q() -> Result<(), Fault> {
    for double in [false, true] {
        for imm in 0..=255_u8 {
            for rd in [0, 31] {
                let op = 0x1e20_1000 | (u32::from(double) << 22) | (u32::from(imm) << 13) | rd;
                assert_eq!(execute(op, 0, 0, 0xa000_0000)?, expected(imm, double), "op={op:08x}");
            }
        }
    }
    Ok(())
}

#[test]
fn immediate_moves_preserve_all_status_and_ignore_rounding_controls() -> Result<(), Fault> {
    for double in [false, true] {
        for imm in [0, 15, 31, 63, 64, 127, 128, 255] {
            for control in 0..32_u64 {
                for fpsr in [0, 0x0800_009f] {
                    let op = 0x1e20_1000 | (u32::from(double) << 22) | (u32::from(imm) << 13) | 31;
                    assert_eq!(
                        execute(op, control << 22, fpsr, (control & 15) << 28)?,
                        expected(imm, double)
                    );
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum CorpusError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    RecordWidth(#[from] std::array::TryFromSliceError),
    #[error("machine failed: {0:?}")]
    Machine(Fault),
    #[error("missing corpus path or invalid hardware fixture")]
    Fixture,
}

impl From<Fault> for CorpusError {
    fn from(value: Fault) -> Self {
        Self::Machine(value)
    }
}

#[test]
#[ignore = "operator-requested complete native/Wasm FMOV immediate state capture"]
fn collect_float_immediate_states() -> Result<(), CorpusError> {
    let directory = std::path::PathBuf::from(SystemEnv.var_os("ARM64_FMOV_CORPUS").ok_or(CorpusError::Fixture)?);
    std::fs::create_dir(&directory)?;
    let mut manifest = String::new();
    let mut count = 0;
    for precision in [0, 1 << 22] {
        for imm in 0..256_u32 {
            for rd in [0, 31] {
                for mode in 0..4_u64 {
                    let op = 0x1e20_1000 | precision | (imm << 13) | rd;
                    let fpcr = (mode << 22) | if imm & 1 == 0 { 0 } else { 0x0700_0000 };
                    let fpsr = if imm & 2 == 0 { 0 } else { 0x0800_009f };
                    let (mut machine, setup) = prepared(op, fpcr, fpsr, u64::from(imm & 15) << 28)?;
                    for _ in 0..setup {
                        machine.instruction()?;
                    }
                    machine.attach_read_only_disk(4096, 4096, 0, &[0])?;
                    machine.set_network_link(false);
                    let input = machine.snapshot();
                    machine.instruction()?;
                    let name = format!("{count:05}");
                    std::fs::write(directory.join(format!("{name}.input")), input)?;
                    std::fs::write(directory.join(format!("{name}.expected")), machine.snapshot())?;
                    manifest.push_str(&format!("{name}\t1\n"));
                    count += 1;
                }
            }
        }
    }
    std::fs::write(directory.join("cases.tsv"), manifest)?;
    assert_eq!(count, 4096);
    Ok(())
}

#[test]
#[ignore = "operator-provided independent native ARM64 FMOV immediate records"]
fn immediate_moves_match_native_hardware_records() -> Result<(), CorpusError> {
    let input = std::fs::read(SystemEnv.var_os("ARM64_FMOV_HW_INPUT").ok_or(CorpusError::Fixture)?)?;
    let expected = std::fs::read(SystemEnv.var_os("ARM64_FMOV_HW_EXPECTED").ok_or(CorpusError::Fixture)?)?;
    if input.len() != 65_536 * 32 || expected.len() != 65_536 * 72 {
        return Err(CorpusError::Fixture);
    }
    let word = |bytes: &[u8], offset| -> Result<u64, CorpusError> {
        Ok(u64::from_le_bytes(bytes[offset..offset + 8].try_into()?))
    };
    let mut actual = Vec::with_capacity(expected.len());
    for (index, (input, expected)) in input
        .as_chunks::<32>()
        .0
        .iter()
        .zip(expected.as_chunks::<72>().0.iter())
        .enumerate()
    {
        let op = u32::from_le_bytes(input[..4].try_into()?);
        let result = execute_record(op, word(input, 8)?, word(input, 16)?, word(input, 24)?)?;
        let bytes: Vec<u8> = result.into_iter().flat_map(u64::to_le_bytes).collect();
        assert_eq!(bytes, expected, "FMOV immediate hardware case {index}, op={op:08x}");
        actual.extend(bytes);
    }
    if let Some(path) = SystemEnv.var_os("ARM64_FMOV_HW_ACTUAL") {
        std::fs::write(path, actual)?;
    }
    eprintln!("FMOV immediate hardware records: 65,536 cases, zero mismatches");
    Ok(())
}
