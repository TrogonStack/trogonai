use trogon_std::env::{ReadEnv, SystemEnv};

use trogon_sandbox_arm64_core::{Fault, Machine};

const DATA: u64 = 0x4000_2000;
const BASES: [u32; 4] = [0x5e21_d800, 0x5e61_d800, 0x7e21_d800, 0x7e61_d800];

fn prepared(op: u32, input: u128, fpcr: u64, fpsr: u64) -> Result<(Machine, usize), Fault> {
    prepared_control(op, input, fpcr, fpsr, 0xa000_0000)
}

fn prepared_control(op: u32, input: u128, fpcr: u64, fpsr: u64, nzcv: u64) -> Result<(Machine, usize), Fault> {
    let source = (op >> 5) & 31;
    let destination = op & 31;
    let setup = [
        0xd2a0_0604,
        0xd518_1044,
        0xd284_0003,
        0xf2a8_0003,
        0xf940_1064,
        0xd51b_4404,
        0xf940_1464,
        0xd51b_4424,
        0xd53b_4424,
        0xf900_4064,
        0xf940_3c64,
        0xd51b_4204,
        0x3dc0_0460 | destination,
        0x3dc0_0060 | source,
        0xd282_4680,
        0xd295_79a1,
    ];
    let tail = [
        op,
        0x3d80_0c60 | destination,
        0x3d80_1060 | source,
        0xd53b_4424,
        0xf900_2864,
        0xd53b_4404,
        0xf900_2c64,
        0xd53b_4204,
        0xf900_3064,
        0xf900_3460,
        0xf900_3861,
    ];
    let mut image = vec![0_u8; 64];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    for instruction in setup.into_iter().chain(tail) {
        image.extend(instruction.to_le_bytes());
    }
    let mut machine = Machine::boot(&image, 1)?;
    for (offset, value) in [
        (0, input as u64),
        (8, (input >> 64) as u64),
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

fn execute_record(op: u32, input: u128, fpcr: u64, fpsr: u64, nzcv: u64) -> Result<[u64; 10], Fault> {
    let (mut machine, setup) = prepared_control(op, input, fpcr, fpsr, nzcv)?;
    for _ in 0..setup + 11 {
        machine.instruction()?;
    }
    let mut record = [0; 10];
    for (field, offset) in [48, 56, 80, 88, 96, 64, 72, 104, 112, 128].into_iter().enumerate() {
        record[field] = machine.load(DATA + offset, 8)?;
    }
    Ok(record)
}

fn execute(op: u32, input: u128, fpcr: u64, fpsr: u64) -> Result<(u128, u64), Fault> {
    let record = execute_record(op, input, fpcr, fpsr, 0xa000_0000)?;
    let output = u128::from(record[0]) | (u128::from(record[1]) << 64);
    let source = u128::from(record[5]) | (u128::from(record[6]) << 64);
    assert_eq!(source, if op & 31 == (op >> 5) & 31 { output } else { input });
    assert_eq!(record[3], fpcr);
    assert_eq!(record[4], 0xa000_0000);
    assert_eq!(record[7], 0x1234);
    assert_eq!(record[8], 0xabcd);
    assert_eq!(record[9], fpsr);
    Ok((output, record[2]))
}

#[test]
fn cold_halt_ucvtf_d0_d0_executes_through_public_machine() -> Result<(), Fault> {
    assert_eq!(execute(0x7e61_d800, u128::MAX, 0, 0)?, (0x43f0_0000_0000_0000, 16));
    Ok(())
}

#[test]
fn all_four_scalar_forms_read_simd_lanes_and_clear_upper_bits() -> Result<(), Fault> {
    for (base, expected, flags) in [
        (BASES[0], 0xbf80_0000_u64, 0),
        (BASES[1], 0xbff0_0000_0000_0000, 0),
        (BASES[2], 0x4f80_0000, 16),
        (BASES[3], 0x43f0_0000_0000_0000, 16),
    ] {
        for (source, destination) in [(0, 0), (1, 0), (1, 1), (31, 0), (0, 31), (31, 31)] {
            assert_eq!(
                execute(base | (source << 5) | destination, u128::MAX, 0, 0)?,
                (u128::from(expected), flags)
            );
        }
    }
    Ok(())
}

#[test]
fn rounding_controls_sticky_status_and_integer_bitpatterns() -> Result<(), Fault> {
    for (base, halfway, positive, negative) in [
        (BASES[0], (1_u64 << 24) + 1, 0x4b80_0000_u64, 0xcb80_0000_u64),
        (
            BASES[1],
            (1_u64 << 53) + 1,
            0x4340_0000_0000_0000,
            0xc340_0000_0000_0000,
        ),
    ] {
        for control in 0..32_u64 {
            for (input, expected) in [
                (halfway, positive + u64::from(control & 3 == 1)),
                (halfway.wrapping_neg(), negative + u64::from(control & 3 == 2)),
            ] {
                assert_eq!(
                    execute(
                        base | 32,
                        u128::from(input) | (u128::from(u64::MAX) << 64),
                        control << 22,
                        0x0800_008f
                    )?,
                    (u128::from(expected), 0x0800_009f)
                );
            }
        }
    }
    for mode in 0..4_u64 {
        assert_eq!(
            execute(BASES[3] | 32, u128::MAX, mode << 22, 0)?,
            (
                if mode < 2 {
                    0x43f0_0000_0000_0000
                } else {
                    0x43ef_ffff_ffff_ffff
                },
                16
            )
        );
        for base in BASES {
            assert_eq!(
                execute(
                    base | 32,
                    0xffff_ffff_ffff_ffff_0000_0000_0000_0000,
                    mode << 22,
                    0x0800_009f
                )?,
                (0, 0x0800_009f)
            );
        }
        assert_eq!(
            execute(BASES[0] | 32, 0x7fc0_0000, mode << 22 | (1 << 25), 0)?,
            (0x4eff_8000, 0)
        );
        assert_eq!(
            execute(BASES[1] | 32, 0x8000_0000_0000_0000, mode << 22, 0)?,
            (0xc3e0_0000_0000_0000, 0)
        );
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
    #[error("missing corpus directory or invalid native oracle fixture")]
    Fixture,
}

impl From<Fault> for CorpusError {
    fn from(value: Fault) -> Self {
        Self::Machine(value)
    }
}

#[test]
#[ignore = "operator-requested complete native/Wasm scalar conversion state capture"]
fn collect_simd_scalar_integer_to_float_states() -> Result<(), CorpusError> {
    let directory = std::path::PathBuf::from(
        SystemEnv
            .var_os("ARM64_SIMD_SCALAR_CORPUS")
            .ok_or(CorpusError::Fixture)?,
    );
    std::fs::create_dir(&directory)?;
    let mut manifest = String::new();
    let mut count = 0;
    for base in BASES {
        for (source, destination) in [(0, 0), (1, 0), (1, 1), (31, 0), (0, 31), (31, 31)] {
            for control in 0..32_u64 {
                for input in [
                    0,
                    1,
                    u64::MAX,
                    1 << 63,
                    0x7fff_ffff,
                    0x8000_0000,
                    0x7fc0_0000,
                    (1 << 24) + 1,
                    ((1_u64 << 24) + 1).wrapping_neg(),
                    (1 << 53) + 1,
                    ((1_u64 << 53) + 1).wrapping_neg(),
                ] {
                    let op = base | (source << 5) | destination;
                    let (mut machine, setup) = prepared(
                        op,
                        u128::from(input) | (u128::from(u64::MAX) << 64),
                        control << 22,
                        0x0800_008f,
                    )?;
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
    assert_eq!(count, 8448);
    Ok(())
}

#[test]
#[ignore = "operator-provided independent native ARM64 scalar conversion records"]
fn scalar_conversions_match_native_hardware_records() -> Result<(), CorpusError> {
    let input = std::fs::read(
        SystemEnv
            .var_os("ARM64_SIMD_SCALAR_HW_INPUT")
            .ok_or(CorpusError::Fixture)?,
    )?;
    let expected = std::fs::read(
        SystemEnv
            .var_os("ARM64_SIMD_SCALAR_HW_EXPECTED")
            .ok_or(CorpusError::Fixture)?,
    )?;
    if input.len() != 393_216 * 40 || expected.len() != 393_216 * 80 {
        return Err(CorpusError::Fixture);
    }
    let mut actual = Vec::with_capacity(expected.len());
    let word = |bytes: &[u8], offset| -> Result<u64, CorpusError> {
        Ok(u64::from_le_bytes(bytes[offset..offset + 8].try_into()?))
    };
    for (index, (input, expected)) in input
        .as_chunks::<40>()
        .0
        .iter()
        .zip(expected.as_chunks::<80>().0.iter())
        .enumerate()
    {
        let op = u32::from_le_bytes(input[32..36].try_into()?);
        let raw = u128::from(word(input, 0)?) | (u128::from(u64::MAX) << 64);
        let result = execute_record(op, raw, word(input, 8)?, word(input, 16)?, word(input, 24)?)?;
        let bytes: Vec<u8> = result.into_iter().flat_map(u64::to_le_bytes).collect();
        assert_eq!(bytes, expected, "hardware scalar conversion case {index}, op={op:08x}");
        actual.extend(bytes);
    }
    if let Some(path) = SystemEnv.var_os("ARM64_SIMD_SCALAR_HW_ACTUAL") {
        std::fs::write(path, actual)?;
    }
    eprintln!(
        "SIMD scalar integer conversion hardware records: {} cases, zero mismatches",
        input.len() / 40
    );
    Ok(())
}
