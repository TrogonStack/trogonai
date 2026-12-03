use trogon_std::env::{ReadEnv, SystemEnv};

#[path = "single_structure/access.rs"]
mod access_tests;

#[path = "support/normal.rs"]
mod common;

use trogon_sandbox_arm64_core::{Fault, Machine};

const DATA: u64 = 0x4002_0000;
const INITIAL: u64 = 0x4003_0000;
const CAPTURE: u64 = 0x4004_0000;
const VBAR: u64 = 0x4005_0000;
const RAM_END: u64 = 0x4010_0000;

struct Fixture {
    machine: Machine,
    target: u64,
    setup: usize,
    capture: usize,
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

fn step(machine: &mut Machine, count: usize) -> Result<(), Fault> {
    for _ in 0..count {
        machine.instruction()?;
    }
    Ok(())
}

fn initial(slot: usize) -> [u8; 16] {
    std::array::from_fn(|lane| 0x80_u8.wrapping_add((slot * 19 + lane) as u8))
}

fn input(offset: usize) -> u8 {
    0x21_u8.wrapping_add((offset * 7) as u8)
}

fn prepared(op: u32, base: u64, offset: u64, control: u64, fp_enabled: bool) -> Result<Fixture, Fault> {
    prepared_access(op, base, offset, control, if fp_enabled { 3 } else { 0 }, false)
}

fn prepared_access(op: u32, base: u64, offset: u64, control: u64, fpen: u32, user: bool) -> Result<Fixture, Fault> {
    let first = op & 31;
    let rn = (op >> 5) & 31;
    let rm = (op >> 16) & 31;
    let mut code = Vec::new();
    constant(&mut code, 21, 3 << 20);
    code.push(0xd518_1055);
    constant(&mut code, 21, VBAR);
    code.push(0xd518_c015);
    constant(&mut code, 20, INITIAL);
    for slot in 0..4 {
        code.push(0x3dc0_0000 | (slot << 10) | (20 << 5) | ((first + slot) % 32));
    }
    constant(&mut code, 22, base);
    code.push(if user && rn == 31 {
        0xd518_4116
    } else {
        0x9100_0000 | (22 << 5) | rn
    });
    if op & (1 << 23) != 0 && rm != 31 && rm != rn {
        constant(&mut code, rm, offset);
    }
    for (value, instruction) in [
        (0x0400_0000, 0xd51b_4417),
        (0x0800_009f, 0xd51b_4437),
        (0xa000_0000, 0xd51b_4217),
    ] {
        constant(&mut code, 23, value);
        code.push(instruction);
    }
    if fpen != 3 {
        constant(&mut code, 21, u64::from(fpen) << 20);
        code.push(0xd518_1055);
    }
    constant(&mut code, 21, 0x0080_0001 | control);
    code.push(0xd518_1015);
    if user {
        code.extend([0x1000_0084, 0xd518_4024, 0xd518_401f, 0xd69f_03e0]);
    }
    let target = 0x4000_1040 + code.len() as u64 * 4;
    let setup = code.len() + 1;
    code.push(op);
    if user {
        code.push(0xd400_0001);
    }
    let mut capture = Vec::new();
    constant(&mut capture, 21, 3 << 20);
    capture.push(0xd518_1055);
    constant(&mut capture, 20, CAPTURE);
    for slot in 0..4 {
        capture.push(0x3d80_0000 | (slot << 10) | (20 << 5) | ((first + slot) % 32));
    }
    capture.extend([
        if user && rn == 31 {
            0xd538_4117
        } else {
            0x9100_0017 | (rn << 5)
        },
        0xf900_2297,
    ]);
    for (slot, instruction) in [
        0xd538_5217,
        0xd538_6017,
        0xd538_4037,
        0xd53b_4417,
        0xd53b_4437,
        0xd53b_4217,
    ]
    .into_iter()
    .enumerate()
    {
        capture.extend([instruction, 0xf900_0297 | (((slot + 9) as u32) << 10)]);
    }
    code.extend(&capture);
    let mut image = vec![0_u8; 64];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    for instruction in code {
        image.extend(instruction.to_le_bytes());
    }
    let mut machine = Machine::boot(&image, 1)?;
    for slot in 0..4 {
        for (lane, byte) in initial(slot).into_iter().enumerate() {
            machine.store(INITIAL + (slot * 16 + lane) as u64, 1, u64::from(byte))?;
        }
    }
    for index in 0..64 {
        if base + index < RAM_END {
            machine.store(base + index, 1, u64::from(input(index as usize)))?;
        }
    }
    for vector in [VBAR + 0x200, VBAR + 0x400] {
        for (index, instruction) in capture.iter().chain([&0x1400_0000]).enumerate() {
            machine.store(vector + index as u64 * 4, 4, u64::from(*instruction))?;
        }
    }
    common::enable_normal_memory(&mut machine, user)?;
    if user {
        machine.store(0x4008_2000 + ((VBAR - 0x4000_0000) >> 12) * 8, 8, VBAR | 0x4c7)?;
    }
    Ok(Fixture {
        machine,
        target,
        setup,
        capture: capture.len(),
    })
}

fn captured_vectors(machine: &mut Machine) -> Result<[[u8; 16]; 4], Fault> {
    let mut vectors = [[0; 16]; 4];
    for (slot, vector) in vectors.iter_mut().enumerate() {
        for half in 0..2 {
            vector[half * 8..half * 8 + 8]
                .copy_from_slice(&machine.load(CAPTURE + (slot * 16 + half * 8) as u64, 8)?.to_le_bytes());
        }
    }
    Ok(vectors)
}

#[derive(Clone, Copy)]
enum Transfer {
    LoadLane(u32),
    StoreLane(u32),
    Replicate(bool),
}

#[derive(Clone, Copy)]
enum Writeback {
    None,
    Immediate,
    Register,
    Alias,
}

#[derive(Clone, Copy)]
struct Encoding {
    registers: u32,
    bytes: u32,
    first: u32,
    rn: u32,
    transfer: Transfer,
    writeback: Writeback,
}

impl Encoding {
    fn word(self) -> u32 {
        let size = self.bytes.ilog2();
        let mut op = 0x0d00_0000
            | (((self.registers - 1) & 1) << 21)
            | (((self.registers - 1) >> 1) << 13)
            | (self.rn << 5)
            | self.first;
        match self.transfer {
            Transfer::Replicate(wide) => {
                op |= (1 << 22) | (3 << 14) | (size << 10) | (u32::from(wide) << 30);
            }
            Transfer::LoadLane(lane) | Transfer::StoreLane(lane) => {
                let packed = (lane << size) | u32::from(self.bytes == 8);
                op |= (u32::from(matches!(self.transfer, Transfer::LoadLane(_))) << 22)
                    | (size.min(2) << 14)
                    | ((packed & 3) << 10)
                    | (((packed >> 2) & 1) << 12)
                    | (((packed >> 3) & 1) << 30);
            }
        }
        match self.writeback {
            Writeback::None => {}
            Writeback::Immediate => op |= (1 << 23) | (31 << 16),
            Writeback::Register => op |= (1 << 23) | (3 << 16),
            Writeback::Alias => op |= (1 << 23) | (self.rn << 16),
        }
        op
    }

    fn expected_vectors(self, completed: u32) -> [[u8; 16]; 4] {
        let mut result = std::array::from_fn(initial);
        for (slot, vector) in result.iter_mut().enumerate().take(completed as usize) {
            match self.transfer {
                Transfer::StoreLane(_) => {}
                Transfer::LoadLane(lane) => {
                    for byte in 0..self.bytes as usize {
                        vector[lane as usize * self.bytes as usize + byte] = input(slot * self.bytes as usize + byte);
                    }
                }
                Transfer::Replicate(wide) => {
                    vector.fill(0);
                    for (byte, value) in vector.iter_mut().enumerate().take(if wide { 16 } else { 8 }) {
                        *value = input(slot * self.bytes as usize + byte % self.bytes as usize);
                    }
                }
            }
        }
        result
    }

    fn base_after(self, base: u64) -> u64 {
        base.wrapping_add(match self.writeback {
            Writeback::None => 0,
            Writeback::Immediate => u64::from(self.registers * self.bytes),
            Writeback::Register => 0x28,
            Writeback::Alias => base,
        })
    }
}

fn missing_page(machine: &mut Machine, address: u64) -> Result<(), Fault> {
    const ROOT: u64 = 0x4008_0000;
    for page in 0..256_u64 {
        machine.store(
            ROOT + 8192 + page * 8,
            8,
            if 0x4000_0000 + page * 4096 == address {
                0
            } else {
                0x4000_0000 + page * 4096 + 0x407
            },
        )?;
    }
    machine.store(ROOT + 4096, 8, ROOT + 8192 + 3)?;
    machine.store(ROOT + 8, 8, ROOT + 4096 + 3)?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum CorpusError {
    #[error("synthetic machine fault: {0:?}")]
    Machine(Fault),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("ARM64_SINGLE_STRUCTURE_CORPUS must name a new directory")]
    Directory,
    #[error("native hardware corpus paths or records are invalid")]
    OracleFixture,
    #[error(transparent)]
    Integer(#[from] std::num::ParseIntError),
}

impl From<Fault> for CorpusError {
    fn from(value: Fault) -> Self {
        Self::Machine(value)
    }
}

fn retain_case(
    mut fixture: Fixture,
    directory: &std::path::Path,
    index: &mut Vec<serde_json::Value>,
    category: &str,
) -> Result<(), CorpusError> {
    step(&mut fixture.machine, fixture.setup)?;
    let op = fixture.machine.load(fixture.target, 4)?;
    fixture.machine.attach_read_only_disk(4096, 4096, 0, &[0])?;
    fixture.machine.set_network_link(false);
    let input = fixture.machine.snapshot();
    fixture.machine.instruction()?;
    let name = format!("{:05}", index.len());
    std::fs::write(directory.join(format!("{name}.input")), input)?;
    std::fs::write(directory.join(format!("{name}.expected")), fixture.machine.snapshot())?;
    index.push(serde_json::json!({"name":name,"steps":1,"opcode":format!("{op:08x}"),"category":category}));
    Ok(())
}

#[test]
#[ignore = "operator-requested complete native/Wasm synthetic state capture"]
fn collect_single_structure_full_states() -> Result<(), CorpusError> {
    let directory = std::path::PathBuf::from(
        SystemEnv
            .var_os("ARM64_SINGLE_STRUCTURE_CORPUS")
            .ok_or(CorpusError::Directory)?,
    );
    std::fs::create_dir(&directory)?;
    let mut index = Vec::new();
    for registers in 1..=4 {
        for bytes in [1, 2, 4, 8] {
            for first in [0, 31] {
                for writeback in [Writeback::None, Writeback::Immediate, Writeback::Register] {
                    for lane in 0..16 / bytes {
                        for transfer in [Transfer::LoadLane(lane), Transfer::StoreLane(lane)] {
                            let encoding = Encoding {
                                registers,
                                bytes,
                                first,
                                rn: 2,
                                transfer,
                                writeback,
                            };
                            retain_case(
                                prepared(encoding.word(), DATA, 0x28, 0, true)?,
                                &directory,
                                &mut index,
                                "lane",
                            )?;
                        }
                    }
                    for wide in [false, true] {
                        let encoding = Encoding {
                            registers,
                            bytes,
                            first,
                            rn: 2,
                            transfer: Transfer::Replicate(wide),
                            writeback,
                        };
                        retain_case(
                            prepared(encoding.word(), DATA, 0x28, 0, true)?,
                            &directory,
                            &mut index,
                            "replicate",
                        )?;
                    }
                }
            }
        }
    }
    for registers in 2..=4 {
        for bytes in [1, 2, 4, 8] {
            for transfer in [
                Transfer::LoadLane(0),
                Transfer::StoreLane(16 / bytes - 1),
                Transfer::Replicate(false),
            ] {
                for writeback in [Writeback::None, Writeback::Immediate, Writeback::Register] {
                    let encoding = Encoding {
                        registers,
                        bytes,
                        first: 31,
                        rn: 31,
                        transfer,
                        writeback,
                    };
                    retain_case(
                        prepared(encoding.word(), DATA, 0x28, 1 << 3, true)?,
                        &directory,
                        &mut index,
                        "sp-base",
                    )?;
                }
                let encoding = Encoding {
                    registers,
                    bytes,
                    first: 2,
                    rn: 2,
                    transfer,
                    writeback: Writeback::Alias,
                };
                retain_case(
                    prepared(encoding.word(), DATA, 0x28, 0, true)?,
                    &directory,
                    &mut index,
                    "post-index-alias",
                )?;
            }
            for transfer in [
                Transfer::LoadLane(0),
                Transfer::LoadLane(16 / bytes - 1),
                Transfer::StoreLane(0),
                Transfer::StoreLane(16 / bytes - 1),
                Transfer::Replicate(false),
                Transfer::Replicate(true),
            ] {
                for completed in 0..registers {
                    for writeback in [Writeback::Immediate, Writeback::Register] {
                        let encoding = Encoding {
                            registers,
                            bytes,
                            first: 31,
                            rn: 2,
                            transfer,
                            writeback,
                        };
                        let mut fixture = prepared(
                            encoding.word(),
                            DATA + 4096 - u64::from(completed * bytes),
                            0x28,
                            0,
                            true,
                        )?;
                        missing_page(&mut fixture.machine, DATA + 4096)?;
                        retain_case(fixture, &directory, &mut index, "translation-prefix-fault")?;
                    }
                }
            }
        }
        for transfer in [
            Transfer::LoadLane(0),
            Transfer::StoreLane(0),
            Transfer::Replicate(false),
            Transfer::Replicate(true),
        ] {
            for user in [false, true] {
                for fpen in 0..4 {
                    let encoding = Encoding {
                        registers,
                        bytes: 4,
                        first: 31,
                        rn: 2,
                        transfer,
                        writeback: Writeback::Immediate,
                    };
                    retain_case(
                        prepared_access(encoding.word(), DATA, 0, 0, fpen, user)?,
                        &directory,
                        &mut index,
                        "fp-access",
                    )?;
                }
                for bytes in [1, 2, 4, 8] {
                    for rn in [2, 31] {
                        let encoding = Encoding {
                            registers,
                            bytes,
                            first: 31,
                            rn,
                            transfer,
                            writeback: Writeback::Immediate,
                        };
                        let control = 2 | (1 << if user { 4 } else { 3 });
                        retain_case(
                            prepared_access(encoding.word(), DATA + 1, 0, control, 3, user)?,
                            &directory,
                            &mut index,
                            "element-or-sp-alignment",
                        )?;
                    }
                }
            }
        }
    }
    if SystemEnv.var_os("ARM64_SINGLE_STRUCTURE_ENCODINGS").is_some() {
        for op in native_opcodes()? {
            for pattern in 0..3 {
                retain_case(
                    native_fixture(op, pattern)?,
                    &directory,
                    &mut index,
                    "native-hardware-pattern",
                )?;
            }
        }
    }
    let manifest = (0..index.len())
        .map(|number| format!("{number:05}\t1\n"))
        .collect::<String>();
    std::fs::write(directory.join("cases.tsv"), manifest)?;
    std::fs::write(directory.join("index.json"), serde_json::to_vec_pretty(&index)?)?;
    eprintln!("complete single-structure synthetic states: {}", index.len());
    Ok(())
}

fn native_opcodes() -> Result<Vec<u32>, CorpusError> {
    let path = SystemEnv
        .var_os("ARM64_SINGLE_STRUCTURE_ENCODINGS")
        .ok_or(CorpusError::OracleFixture)?;
    let rows: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let opcodes = rows
        .as_array()
        .ok_or(CorpusError::OracleFixture)?
        .iter()
        .map(|row| {
            Ok(u32::from_str_radix(
                row["opcode"].as_str().ok_or(CorpusError::OracleFixture)?,
                16,
            )?)
        })
        .collect::<Result<Vec<_>, CorpusError>>()?;
    assert_eq!(opcodes.len(), 216);
    Ok(opcodes)
}

fn native_fixture(op: u32, pattern: u32) -> Result<Fixture, Fault> {
    let mut fixture = prepared(op, DATA + 96, 40, 0, true)?;
    for byte in 0..64_u32 {
        let value = ((byte * 37 + pattern * 97) ^ 0x5a) as u8;
        fixture.machine.store(INITIAL + u64::from(byte), 1, u64::from(value))?;
    }
    for byte in 0..256_u32 {
        let value = ((byte * 73 + pattern * 61) ^ ((byte >> 3) * 29) ^ 0xa5) as u8;
        fixture.machine.store(DATA + u64::from(byte), 1, u64::from(value))?;
    }
    Ok(fixture)
}

#[test]
#[ignore = "requires operator-provided frozen native ARM64 structure records"]
fn public_machine_matches_native_hardware_structure_records() -> Result<(), CorpusError> {
    let actual_path = SystemEnv
        .var_os("ARM64_SINGLE_STRUCTURE_NATIVE")
        .ok_or(CorpusError::OracleFixture)?;
    let opcodes = native_opcodes()?;
    let records = std::fs::read(actual_path)?;
    assert_eq!(opcodes.len(), 216);
    assert_eq!(records.len(), 216 * 3 * 336);
    for (index, record) in records.as_chunks::<336>().0.iter().enumerate() {
        let case = u32::from_le_bytes(record[..4].try_into().map_err(|_| CorpusError::OracleFixture)?) as usize;
        let pattern = u32::from_le_bytes(record[4..8].try_into().map_err(|_| CorpusError::OracleFixture)?);
        let writeback = u64::from_le_bytes(record[8..16].try_into().map_err(|_| CorpusError::OracleFixture)?);
        assert_eq!((case, pattern as usize), (index / 3, index % 3));
        let op = opcodes[case];
        assert_eq!(op & 31, 31);
        let mut fixture = native_fixture(op, pattern)?;
        step(&mut fixture.machine, fixture.setup + 1 + fixture.capture)?;
        let vectors = captured_vectors(&mut fixture.machine)?;
        assert_eq!(vectors.as_flattened(), &record[16..80], "case {case} pattern {pattern}");
        assert_eq!(
            fixture.machine.load(CAPTURE + 64, 8)? - (DATA + 96),
            writeback,
            "case {case} pattern {pattern}"
        );
        for (byte, expected) in record[80..].iter().enumerate() {
            assert_eq!(
                fixture.machine.load(DATA + byte as u64, 1)?,
                u64::from(*expected),
                "case {case} pattern {pattern} byte {byte}"
            );
        }
    }
    eprintln!(
        "native hardware/Machine:216encodings*3patterns=648records, complete vectors+256memorybytes+normalizedwriteback match"
    );
    Ok(())
}
