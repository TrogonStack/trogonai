use std::io::Write;
use trogon_std::env::{ReadEnv, SystemEnv};

use trogon_sandbox_arm64_core::{Fault, Machine};

#[derive(Debug, thiserror::Error)]
enum FixtureError {
    #[error("machine fixture fault: {0:?}")]
    Machine(Fault),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl From<Fault> for FixtureError {
    fn from(fault: Fault) -> Self {
        Self::Machine(fault)
    }
}

const DATA: u64 = 0x4002_0000;
const CAPTURE: u64 = 0x4001_8000;
const VBAR: u64 = 0x4001_0000;
const ROOT: u64 = 0x4000_8000;
const SENTINEL: u64 = 0x8fed_cba9_8765_4321;
const VECTOR: [u8; 16] = [0x5a; 16];

#[derive(Clone, Copy)]
enum Level {
    El0,
    El1,
}

impl Level {
    fn abort_class(self) -> u64 {
        match self {
            Self::El0 => 0x24,
            Self::El1 => 0x25,
        }
    }

    fn stack_control(self) -> u64 {
        match self {
            Self::El0 => 1 << 4,
            Self::El1 => 1 << 3,
        }
    }
}

#[derive(Clone, Copy, Default)]
enum DataMapping {
    #[default]
    User,
    Privileged,
    Missing,
    AccessFlagClear,
    ReadOnly,
}

struct Case {
    op: u32,
    address: u64,
    level: Level,
    control: u64,
    mapping: DataMapping,
    stack: bool,
    fp_enabled: bool,
    watchpoint: bool,
    attribute: u8,
    attribute_index: u8,
    unused_mair: u64,
    second_attribute: Option<u8>,
    shareability: u64,
    mmu: bool,
    pan: bool,
    capture_first: u32,
}

impl Case {
    fn new(op: u32, address: u64, level: Level, control: u64) -> Self {
        Self {
            op,
            address,
            level,
            control,
            mapping: DataMapping::User,
            stack: false,
            fp_enabled: true,
            watchpoint: false,
            attribute: 0xff,
            attribute_index: 0,
            unused_mair: 0,
            second_attribute: None,
            shareability: 0,
            mmu: true,
            pan: false,
            capture_first: 0,
        }
    }
}

struct Fixture {
    machine: Machine,
    target: u64,
    handler_steps: usize,
}

struct Captured {
    first: u64,
    second: u64,
    base: u64,
    syndrome: u64,
    address: u64,
    return_pc: u64,
    vectors: [[u8; 16]; 2],
    par: u64,
    mair: u64,
}

fn constant(code: &mut Vec<u32>, register: u32, value: u64) {
    for half in 0..4 {
        let opcode = if half == 0 { 0xd280_0000 } else { 0xf280_0000 };
        code.push(opcode | (half << 21) | (((value >> (16 * half)) as u32 & 0xffff) << 5) | register);
    }
}

fn step(machine: &mut Machine, count: usize) -> Result<(), FixtureError> {
    for _ in 0..count {
        machine.instruction()?;
    }
    Ok(())
}

fn bytes(machine: &mut Machine, address: u64, count: usize) -> Result<Vec<u8>, Fault> {
    (0..count)
        .map(|offset| machine.load(address + offset as u64, 1).map(|v| v as u8))
        .collect()
}

fn configured_mair(case: &Case) -> u64 {
    let code_index = (case.attribute_index + 1) % 8;
    let mut value = case.unused_mair;
    for (index, byte) in [(case.attribute_index, case.attribute), (code_index, 0xff)] {
        value = (value & !(255_u64 << (index * 8))) | (u64::from(byte) << (index * 8));
    }
    if let Some(byte) = case.second_attribute {
        let index = (case.attribute_index + 2) % 8;
        value = (value & !(255_u64 << (index * 8))) | (u64::from(byte) << (index * 8));
    }
    value
}

fn prepared(case: &Case) -> Result<Fixture, FixtureError> {
    let mut code = Vec::new();
    for (value, system_register) in [
        (VBAR, 0xd518_c014),
        (ROOT, 0xd518_2014),
        (25, 0xd518_2054),
        (configured_mair(case), 0xd518_a214),
        (3 << 20, 0xd518_1054),
    ] {
        constant(&mut code, 20, value);
        code.push(system_register);
    }
    constant(&mut code, 5, 0x4001_a000);
    code.extend([0x3dc0_00a0, 0x3dc0_04a1, 0x3dc0_00bf]);
    constant(&mut code, 0, SENTINEL);
    constant(&mut code, 1, !SENTINEL);
    constant(&mut code, 2, case.address);
    constant(&mut code, 10, CAPTURE);
    if case.stack {
        code.push(match case.level {
            Level::El0 => 0xd518_4102,
            Level::El1 => 0x9100_005f,
        });
    }
    if case.watchpoint {
        constant(&mut code, 4, DATA);
        code.push(0xd510_00c4);
        constant(&mut code, 4, 0x1fff);
        code.push(0xd510_00e4);
        constant(&mut code, 4, 0xa000);
        code.extend([0xd510_0244, 0xd503_48ff]);
    }
    if !case.fp_enabled {
        code.push(0xd518_105f);
    }
    if case.pan {
        code.push(0xd500_419f);
    }
    constant(&mut code, 20, case.control | (1 << 23) | u64::from(case.mmu));
    code.push(0xd518_1014);
    if matches!(case.level, Level::El0) {
        code.extend([0x1000_0084, 0xd518_4024, 0xd518_401f, 0xd69f_03e0]);
    }
    let setup = code.len() + 1;
    let target = 0x4000_1040 + code.len() as u64 * 4;
    code.extend([case.op, 0xd400_0001]);
    let mut image = vec![0_u8; 64];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    for op in code {
        image.extend(op.to_le_bytes());
    }
    let mut machine = Machine::boot(&image, 1)?;
    machine.store(ROOT + 8, 8, 0x4000_9003)?;
    machine.store(0x4000_9000, 8, 0x4000_a003)?;
    let code_index = u64::from((case.attribute_index + 1) % 8);
    for page in [1_u64, 16, 24, 26] {
        let flags = if matches!(page, 1 | 16) { 0x4c3 } else { 0x443 };
        machine.store(
            0x4000_a000 + page * 8,
            8,
            0x4000_0000 + page * 4096 + flags + code_index * 4,
        )?;
    }
    let data_flags = match case.mapping {
        DataMapping::User => Some(0x443),
        DataMapping::Privileged => Some(0x403),
        DataMapping::Missing => None,
        DataMapping::AccessFlagClear => Some(0x43),
        DataMapping::ReadOnly => Some(0x4c3),
    };
    if let Some(flags) = data_flags {
        machine.store(
            0x4000_a100,
            8,
            DATA + flags + u64::from(case.attribute_index) * 4 + (case.shareability << 8),
        )?;
    }
    if case.second_attribute.is_some() {
        let index = u64::from((case.attribute_index + 2) % 8);
        machine.store(0x4000_a108, 8, DATA + 4096 + 0x443 + index * 4)?;
    }
    for offset in 0..64 {
        machine.store(DATA + offset, 1, 0x80 + offset)?;
    }
    for offset in (0..32).step_by(8) {
        machine.store(0x4001_a000 + offset, 8, 0x5a5a_5a5a_5a5a_5a5a)?;
    }
    let handler: [u32; 19] = [
        0xd500_409f,
        0xf900_0140,
        0xf900_0541,
        0xf900_0942,
        0xd538_5203,
        0xf900_0d43,
        0xd538_6003,
        0xf900_1143,
        0xd538_4023,
        0xf900_1543,
        0xd2a0_0603,
        0xd518_1043,
        0x3d80_0d40 | case.capture_first,
        0x3d80_1140 | ((case.capture_first + 1) % 32),
        0xd538_7403,
        0xf900_2943,
        0xd538_a203,
        0xf900_2d43,
        0x1400_0000,
    ];
    for vector in [VBAR + 0x200, VBAR + 0x400] {
        for (index, op) in handler.iter().enumerate() {
            machine.store(vector + index as u64 * 4, 4, u64::from(*op))?;
        }
    }
    step(&mut machine, setup)?;
    Ok(Fixture {
        machine,
        target,
        handler_steps: handler.len(),
    })
}

fn finish(fixture: &mut Fixture) -> Result<Captured, FixtureError> {
    let corpus = SystemEnv.var_os("ARM64_MEMORY_CORPUS").map(std::path::PathBuf::from);
    let input = if corpus.is_some() {
        fixture.machine.attach_read_only_disk(4096, 4096, 0, &[0])?;
        fixture.machine.set_network_link(false);
        Some(fixture.machine.snapshot())
    } else {
        None
    };
    step(&mut fixture.machine, fixture.handler_steps + 2)?;
    if let (Some(directory), Some(input)) = (corpus, input) {
        let mut identity = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hasher::write(&mut identity, &input);
        let name = format!("{:016x}", std::hash::Hasher::finish(&identity));
        std::fs::create_dir_all(&directory)?;
        std::fs::write(directory.join(format!("{name}.input")), input)?;
        std::fs::write(directory.join(format!("{name}.expected")), fixture.machine.snapshot())?;
        let mut manifest = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("cases.tsv"))?;
        writeln!(manifest, "{name}\t{}", fixture.handler_steps + 2)?;
    }
    let machine = &mut fixture.machine;
    let mut vectors = [[0; 16]; 2];
    for (index, value) in vectors.iter_mut().enumerate() {
        value.copy_from_slice(&bytes(machine, CAPTURE + 48 + index as u64 * 16, 16)?);
    }
    Ok(Captured {
        first: machine.load(CAPTURE, 8)?,
        second: machine.load(CAPTURE + 8, 8)?,
        base: machine.load(CAPTURE + 16, 8)?,
        syndrome: machine.load(CAPTURE + 24, 8)?,
        address: machine.load(CAPTURE + 32, 8)?,
        return_pc: machine.load(CAPTURE + 40, 8)?,
        vectors,
        par: machine.load(CAPTURE + 80, 8)?,
        mair: machine.load(CAPTURE + 88, 8)?,
    })
}

fn alignment_fault(captured: &Captured, fixture: &Fixture, case: &Case, write: bool, address: u64) {
    assert_eq!(
        captured.syndrome,
        (case.level.abort_class() << 26) | (1 << 25) | (u64::from(write) << 6) | 0x21
    );
    assert_eq!(captured.address, address);
    assert_eq!(captured.return_pc, fixture.target);
    assert_eq!(captured.base, case.address);
    assert_eq!(captured.first, SENTINEL);
    assert_eq!(captured.second, !SENTINEL);
    assert_eq!(captured.vectors, [VECTOR; 2]);
}

#[test]
fn scalar_alignment_observes_element_width_control_privilege_and_restore() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for (width, load, store) in [
            (1, 0x3940_0040, 0x3900_0040),
            (2, 0x7940_0040, 0x7900_0040),
            (4, 0xb940_0040, 0xb900_0040),
            (8, 0xf940_0040, 0xf900_0040),
        ] {
            for control in [0, 2] {
                for residue in 0..width {
                    for (op, write) in [(load, false), (store, true)] {
                        let case = Case::new(op, DATA + residue, level, control);
                        let original = prepared(&case)?;
                        let restored = Machine::restore(&original.machine.snapshot())?;
                        for machine in [original.machine, restored] {
                            let mut fixture = Fixture { machine, ..original };
                            let captured = finish(&mut fixture)?;
                            if control == 2 && residue != 0 {
                                alignment_fault(&captured, &fixture, &case, write, case.address);
                                assert_eq!(bytes(&mut fixture.machine, DATA, 32)?, (0x80..0xa0).collect::<Vec<_>>());
                            } else {
                                assert_eq!(captured.syndrome >> 26, 0x15);
                                assert_eq!(captured.return_pc, fixture.target + 8);
                                if write {
                                    assert_eq!(
                                        bytes(&mut fixture.machine, case.address, width as usize)?,
                                        SENTINEL.to_le_bytes()[..width as usize]
                                    );
                                } else {
                                    let mut expected = [0; 8];
                                    for (offset, byte) in expected[..width as usize].iter_mut().enumerate() {
                                        *byte = 0x80 + residue as u8 + offset as u8;
                                    }
                                    assert_eq!(captured.first, u64::from_le_bytes(expected));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn pairs_vectors_and_structures_use_architectural_elements_instead_of_host_chunks() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for (op, element, vector, pair, write) in [
            (0x2940_0440, 4, false, true, false),
            (0xa940_0440, 8, false, true, false),
            (0x6940_0440, 4, false, true, false),
            (0xa900_0440, 8, false, true, true),
            (0x3dc0_0040, 16, true, false, false),
            (0x3d80_0040, 16, true, false, true),
            (0xad40_0440, 16, true, true, false),
            (0xad00_0440, 16, true, true, true),
            (0x4c40_7040, 1, true, false, false),
            (0x4c40_7440, 2, true, false, false),
            (0x4c40_7840, 4, true, false, false),
            (0x4c40_7c40, 8, true, false, false),
            (0x4c00_7c40, 8, true, false, true),
        ] {
            for control in [0, 2] {
                for residue in 0..element {
                    let case = Case::new(op, DATA + element + residue, level, control);
                    let mut fixture = prepared(&case)?;
                    let captured = finish(&mut fixture)?;
                    if control == 2 && residue != 0 {
                        alignment_fault(&captured, &fixture, &case, write, case.address);
                        assert_eq!(bytes(&mut fixture.machine, DATA, 64)?, (0x80..0xc0).collect::<Vec<_>>());
                    } else {
                        assert_eq!(captured.syndrome >> 26, 0x15);
                        if vector && !write {
                            let expected: Vec<u8> = (0..16)
                                .map(|offset| (0x80 + element + residue + offset) as u8)
                                .collect();
                            assert_eq!(captured.vectors[0].as_slice(), expected);
                            if pair {
                                let expected: Vec<u8> = (0..16)
                                    .map(|offset| (0x90 + element + residue + offset) as u8)
                                    .collect();
                                assert_eq!(captured.vectors[1].as_slice(), expected);
                            }
                        } else if !vector && !write {
                            let mut expected = [0; 8];
                            for (offset, byte) in expected[..element as usize].iter_mut().enumerate() {
                                *byte = (0x80 + element + residue + offset as u64) as u8;
                            }
                            let first = u64::from_le_bytes(expected);
                            assert_eq!(
                                captured.first,
                                if op == 0x6940_0440 {
                                    first as u32 as i32 as i64 as u64
                                } else {
                                    first
                                }
                            );
                        } else if vector {
                            assert_eq!(
                                bytes(&mut fixture.machine, case.address, if pair { 32 } else { 16 })?,
                                vec![0x5a; if pair { 32 } else { 16 }]
                            );
                        } else {
                            assert_eq!(bytes(&mut fixture.machine, case.address, 8)?, SENTINEL.to_le_bytes());
                            assert_eq!(
                                bytes(&mut fixture.machine, case.address + 8, 8)?,
                                (!SENTINEL).to_le_bytes()
                            );
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn effective_address_alignment_precedes_translation_permissions_and_data_watchpoints() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for mapping in [DataMapping::User, DataMapping::Privileged, DataMapping::Missing] {
            for (op, write) in [
                (0xf940_0040, false),
                (0xf900_0040, true),
                (0xf840_0840, false),
                (0xf800_0840, true),
            ] {
                let mut case = Case::new(op, DATA + 1, level, 2);
                case.mapping = mapping;
                case.watchpoint = true;
                let mut fixture = prepared(&case)?;
                let captured = finish(&mut fixture)?;
                alignment_fault(&captured, &fixture, &case, write, case.address);
            }
        }
    }
    Ok(())
}

#[test]
fn disabled_alignment_retains_translation_permission_and_watchpoint_outcomes() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for mapping in [DataMapping::User, DataMapping::Privileged, DataMapping::Missing] {
            for (op, unprivileged) in [(0xf940_0040, false), (0xf840_0840, true)] {
                let mut case = Case::new(op, DATA + 1, level, 0);
                case.mapping = mapping;
                case.watchpoint = true;
                let mut fixture = prepared(&case)?;
                let captured = finish(&mut fixture)?;
                let (class, status) = match mapping {
                    DataMapping::Missing => (level.abort_class(), 7),
                    DataMapping::Privileged if matches!(level, Level::El0) || unprivileged => (level.abort_class(), 15),
                    _ => (if matches!(level, Level::El0) { 0x34 } else { 0x35 }, 0x22),
                };
                assert_eq!(captured.syndrome, (class << 26) | (1 << 25) | status);
                assert_eq!(captured.return_pc, fixture.target);
                assert_eq!(captured.address, case.address);
                assert_eq!(captured.first, SENTINEL);
            }
        }
    }
    Ok(())
}

#[test]
fn stack_and_fp_access_checks_precede_data_alignment() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for fp_enabled in [false, true] {
            let mut case = Case::new(0x3dc0_03e0, DATA + 8, level, 2 | level.stack_control());
            case.stack = true;
            case.fp_enabled = fp_enabled;
            let mut fixture = prepared(&case)?;
            let captured = finish(&mut fixture)?;
            assert_eq!(captured.syndrome >> 26, if fp_enabled { 0x26 } else { 7 });
            assert_eq!(captured.return_pc, fixture.target);
            assert_eq!(captured.vectors, [VECTOR; 2]);
        }
        let mut case = Case::new(0xf840_8fe0, DATA + 8, level, 2 | level.stack_control());
        case.stack = true;
        let mut fixture = prepared(&case)?;
        assert_eq!(finish(&mut fixture)?.syndrome >> 26, 0x26);
        let mut case = Case::new(0x3dc0_03e0, DATA, level, 2 | level.stack_control());
        case.stack = true;
        let mut fixture = prepared(&case)?;
        assert_eq!(finish(&mut fixture)?.syndrome >> 26, 0x15);
    }
    Ok(())
}

#[test]
fn pre_and_post_index_faults_leave_base_unchanged_while_success_writes_back() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for (op, base, accessed, fault) in [
            (0xf840_1c40, DATA, DATA + 1, true),
            (0xf840_1440, DATA + 1, DATA + 1, true),
            (0xf840_1440, DATA, DATA, false),
        ] {
            let case = Case::new(op, base, level, 2);
            let mut fixture = prepared(&case)?;
            let captured = finish(&mut fixture)?;
            if fault {
                alignment_fault(&captured, &fixture, &case, false, accessed);
            } else {
                assert_eq!(captured.syndrome >> 26, 0x15);
                assert_eq!(captured.base, DATA + 1);
                assert_eq!(captured.first, 0x8786_8584_8382_8180);
            }
        }
    }
    Ok(())
}

#[test]
fn lane_and_replicate_alignment_uses_loaded_element_without_widening_the_requirement() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for (op, size) in [(0x0d40_5840, 2), (0x4d40_c840, 4)] {
            for residue in 0..size {
                let case = Case::new(op, DATA + size + residue, level, 2);
                let mut fixture = prepared(&case)?;
                let captured = finish(&mut fixture)?;
                if residue == 0 {
                    assert_eq!(captured.syndrome >> 26, 0x15);
                    let mut expected = VECTOR;
                    if size == 2 {
                        expected[6..8].copy_from_slice(&[0x82, 0x83]);
                    } else {
                        for lane in expected.as_chunks_mut::<4>().0.iter_mut() {
                            lane.copy_from_slice(&[0x84, 0x85, 0x86, 0x87]);
                        }
                    }
                    assert_eq!(captured.vectors[0], expected);
                } else {
                    alignment_fault(&captured, &fixture, &case, false, case.address);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn prefetch_and_address_translation_do_not_acquire_ordinary_data_alignment_checks() -> Result<(), FixtureError> {
    for op in [0xf980_0040, 0xd508_7802] {
        let case = Case::new(op, DATA + 1, Level::El1, 2);
        let mut fixture = prepared(&case)?;
        assert_eq!(finish(&mut fixture)?.syndrome >> 26, 0x15);
    }
    Ok(())
}

#[test]
fn every_mair_byte_has_baseline_memory_and_par_behavior_without_optional_features() -> Result<(), FixtureError> {
    for raw in 0_u8..=255 {
        let normal = raw >> 4 != 0 && raw & 15 != 0;
        let allocated_device = matches!(raw, 0 | 4 | 8 | 12);
        let resolved = if normal || allocated_device { raw } else { 0 };
        for index in 0..8 {
            let mut case = Case::new(0xd508_7802, DATA + 1, Level::El1, 4);
            case.attribute = raw;
            case.attribute_index = index;
            case.unused_mair = 0x4040_4040_4040_4040;
            let mut fixture = prepared(&case)?;
            let captured = finish(&mut fixture)?;
            assert_eq!(captured.syndrome >> 26, 0x15, "MAIR {raw:02x}, slot {index}");
            assert_eq!(captured.par >> 56, u64::from(resolved), "MAIR {raw:02x}, slot {index}");
            assert_eq!(captured.par & 1, 0);
            assert_eq!(captured.mair, configured_mair(&case));
        }
        let mut case = Case::new(0xf940_0040, DATA + 1, Level::El1, 4);
        case.attribute = raw;
        let mut fixture = prepared(&case)?;
        let captured = finish(&mut fixture)?;
        if normal {
            assert_eq!(captured.syndrome >> 26, 0x15, "MAIR {raw:02x}");
            assert_eq!(captured.first, 0x8887_8685_8483_8281);
        } else {
            alignment_fault(&captured, &fixture, &case, false, DATA + 1);
        }
    }
    Ok(())
}

#[test]
fn par_reports_effective_attributes_and_shareability_while_mair_keeps_raw_bytes() -> Result<(), FixtureError> {
    for raw in [0, 4, 8, 12, 0x44, 0x11, 0x14, 0x41, 0x4f, 0xf4, 0xff] {
        for cache in [0, 4] {
            for shareability in 0..4 {
                let mut case = Case::new(0xd508_7802, DATA + 1, Level::El1, cache);
                case.attribute = raw;
                case.shareability = shareability;
                let mut fixture = prepared(&case)?;
                let captured = finish(&mut fixture)?;
                let normal = raw >> 4 != 0 && raw & 15 != 0;
                let effective = if normal && cache == 0 { 0x44 } else { raw };
                let expected_shareability = if !normal || effective == 0x44 || shareability == 1 {
                    2
                } else {
                    shareability
                };
                assert_eq!(captured.par >> 56, u64::from(effective));
                assert_eq!((captured.par >> 7) & 3, expected_shareability);
                assert_eq!(captured.par & 0x0000_00ff_ffff_f000, DATA);
                assert_eq!(captured.par & 0x801, 0x800);
                assert_eq!(captured.mair, configured_mair(&case));
            }
        }
    }
    Ok(())
}

#[test]
fn disabled_mmu_data_is_device_even_with_cache_enabled_but_probe_and_fetch_are_not_data() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for control in [0, 4, 1 << 12, (1 << 12) | 4] {
            for (op, write) in [(0xf940_0040, false), (0xf900_0040, true)] {
                let mut case = Case::new(op, DATA + 1, level, control);
                case.mmu = false;
                let mut fixture = prepared(&case)?;
                let captured = finish(&mut fixture)?;
                alignment_fault(&captured, &fixture, &case, write, DATA + 1);
            }
        }
    }
    let mut case = Case::new(0xd508_7802, DATA + 1, Level::El1, 4);
    case.mmu = false;
    let mut fixture = prepared(&case)?;
    let captured = finish(&mut fixture)?;
    assert_eq!(captured.syndrome >> 26, 0x15);
    assert_eq!(captured.par >> 56, 0);
    assert_eq!((captured.par >> 7) & 3, 2);
    Ok(())
}

#[test]
fn device_alignment_follows_walk_and_access_flag_but_precedes_permission_pan_and_watchpoint() -> Result<(), FixtureError>
{
    for level in [Level::El0, Level::El1] {
        for mapping in [
            DataMapping::User,
            DataMapping::Privileged,
            DataMapping::ReadOnly,
            DataMapping::AccessFlagClear,
            DataMapping::Missing,
        ] {
            for (op, write) in [(0xf940_0040, false), (0xf900_0040, true)] {
                let mut case = Case::new(op, DATA + 1, level, 0);
                case.attribute = 0;
                case.mapping = mapping;
                case.pan = true;
                case.watchpoint = true;
                let mut fixture = prepared(&case)?;
                let captured = finish(&mut fixture)?;
                let status = match mapping {
                    DataMapping::AccessFlagClear => 11,
                    DataMapping::Missing => 7,
                    _ => 0x21,
                };
                assert_eq!(
                    captured.syndrome,
                    (level.abort_class() << 26) | (1 << 25) | (u64::from(write) << 6) | status
                );
                assert_eq!(captured.return_pc, fixture.target);
                assert_eq!(captured.address, DATA + 1);
                assert_eq!(captured.first, SENTINEL);
                assert_eq!(captured.base, DATA + 1);
            }
        }
    }
    Ok(())
}

#[test]
fn device_q_access_keeps_sixteen_byte_alignment_while_structures_keep_their_element_width() -> Result<(), FixtureError>
{
    for level in [Level::El0, Level::El1] {
        for (op, address, write, fault) in [
            (0x3dc0_0040, DATA + 8, false, true),
            (0x3d80_0040, DATA + 8, true, true),
            (0xad40_0440, DATA + 8, false, true),
            (0xad00_0440, DATA + 8, true, true),
            (0x3dc0_0040, DATA + 16, false, false),
            (0x4c40_7040, DATA + 1, false, false),
            (0x4c40_7440, DATA + 1, false, true),
            (0x4c40_7c40, DATA + 8, false, false),
        ] {
            let mut case = Case::new(op, address, level, 0);
            case.attribute = 0;
            let mut fixture = prepared(&case)?;
            let captured = finish(&mut fixture)?;
            if fault {
                alignment_fault(&captured, &fixture, &case, write, address);
                assert_eq!(bytes(&mut fixture.machine, DATA, 64)?, (0x80..0xc0).collect::<Vec<_>>());
            } else {
                assert_eq!(captured.syndrome >> 26, 0x15);
                let expected: Vec<u8> = (0..16).map(|i| (0x80 + address - DATA + i) as u8).collect();
                assert_eq!(captured.vectors[0].as_slice(), expected);
            }
        }
    }
    Ok(())
}

#[test]
fn normal_to_device_cross_page_keeps_original_alignment_and_prior_store_effects() -> Result<(), FixtureError> {
    for (op, write) in [
        (0xf940_0040, false),
        (0xf900_0040, true),
        (0x3dc0_0040, false),
        (0x3d80_0040, true),
    ] {
        let mut case = Case::new(op, DATA + 4092, Level::El1, 0);
        case.second_attribute = Some(0);
        let mut fixture = prepared(&case)?;
        for offset in 0..20 {
            fixture.machine.store(case.address + offset, 1, 0xa5)?;
        }
        let captured = finish(&mut fixture)?;
        assert_eq!(
            captured.syndrome,
            (0x25 << 26) | (1 << 25) | (u64::from(write) << 6) | 0x21
        );
        assert_eq!(captured.address, DATA + 4096);
        assert_eq!(captured.return_pc, fixture.target);
        assert_eq!(captured.first, SENTINEL);
        assert_eq!(captured.vectors[0], VECTOR);
        let expected = if write {
            if op == 0xf900_0040 {
                SENTINEL.to_le_bytes()[..4].to_vec()
            } else {
                vec![0x5a; 4]
            }
        } else {
            vec![0xa5; 4]
        };
        assert_eq!(bytes(&mut fixture.machine, case.address, 4)?, expected);
        assert_eq!(bytes(&mut fixture.machine, DATA + 4096, 16)?, vec![0xa5; 16]);
    }
    Ok(())
}

#[test]
fn aligned_device_permission_and_watchpoint_priority_survives_the_attribute_refactor() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for mapping in [DataMapping::User, DataMapping::Privileged, DataMapping::ReadOnly] {
            for pan in [false, true] {
                for (op, write) in [(0xf940_0040, false), (0xf900_0040, true)] {
                    let mut case = Case::new(op, DATA, level, 0);
                    case.attribute = 0;
                    case.mapping = mapping;
                    case.pan = pan;
                    case.watchpoint = true;
                    let mut fixture = prepared(&case)?;
                    let captured = finish(&mut fixture)?;
                    let denied =
                        match mapping {
                            DataMapping::Privileged => matches!(level, Level::El0),
                            DataMapping::ReadOnly if write => true,
                            _ => false,
                        } || (matches!(level, Level::El1) && pan && !matches!(mapping, DataMapping::Privileged));
                    let class = if denied {
                        level.abort_class()
                    } else if matches!(level, Level::El0) {
                        0x34
                    } else {
                        0x35
                    };
                    let status = if denied { 15 } else { 0x22 };
                    assert_eq!(
                        captured.syndrome,
                        (class << 26) | (1 << 25) | (u64::from(write) << 6) | status
                    );
                    assert_eq!(captured.address, DATA);
                    assert_eq!(captured.first, SENTINEL);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn cache_zero_uses_device_policy_before_any_of_the_block_stores() -> Result<(), FixtureError> {
    for attribute in [0, 4, 8, 12, 0xff] {
        let mut case = Case::new(0xd50b_7422, DATA, Level::El1, 0);
        case.attribute = attribute;
        let mut fixture = prepared(&case)?;
        let captured = finish(&mut fixture)?;
        if attribute == 0xff {
            assert_eq!(captured.syndrome >> 26, 0x15);
            assert_eq!(bytes(&mut fixture.machine, DATA, 64)?, vec![0; 64]);
        } else {
            alignment_fault(&captured, &fixture, &case, true, DATA);
            assert_eq!(bytes(&mut fixture.machine, DATA, 64)?, (0x80..0xc0).collect::<Vec<_>>());
        }
    }
    Ok(())
}

#[test]
fn ordered_and_exclusive_classes_keep_stronger_alignment_with_a_disabled() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for attribute in [0, 0xff] {
            for (op, address, write) in [
                (0xc85f_7c40, DATA + 1, false),
                (0xc87f_0440, DATA + 8, false),
                (0xc801_7c40, DATA + 1, true),
                (0xf8bf_c040, DATA + 1, false),
            ] {
                let mut case = Case::new(op, address, level, 0);
                case.attribute = attribute;
                let original = prepared(&case)?;
                let restored = Machine::restore(&original.machine.snapshot())?;
                for machine in [original.machine, restored] {
                    let mut fixture = Fixture { machine, ..original };
                    let captured = finish(&mut fixture)?;
                    alignment_fault(&captured, &fixture, &case, write, address);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn simd_pair_later_page_fault_preserves_both_destinations() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for (bytes, op) in [(4, 0x2cc1_0440), (8, 0x6cc1_0440), (16, 0xacc1_0440)] {
            for completed in [bytes / 2, bytes] {
                let case = Case::new(op, DATA + 4096 - completed, level, 0);
                let mut fixture = prepared(&case)?;
                let captured = finish(&mut fixture)?;
                assert_eq!(captured.syndrome & 63, 7);
                assert_eq!(captured.return_pc, fixture.target);
                assert_eq!(captured.base, case.address);
                assert_eq!(captured.vectors, [VECTOR; 2], "bytes={bytes} completed={completed}");
            }
        }
    }
    Ok(())
}

#[test]
fn structure_later_page_fault_commits_only_completed_lanes() -> Result<(), FixtureError> {
    for level in [Level::El0, Level::El1] {
        for q in [0_u32, 1] {
            for fields in [1_u32, 2, 3, 4] {
                for size in 0..=3_u32 {
                    if q == 0 && size == 3 && fields != 1 {
                        continue;
                    }
                    let width = 1_u64 << size;
                    for completed in [0_u64, 1, 2, 3] {
                        if completed >= 2 * ((8 << q) / width) {
                            continue;
                        }
                        let opcode = match fields {
                            1 => 10,
                            2 => 8,
                            3 => 4,
                            _ => 0,
                        };
                        let op = 0x0cdf_0040 | (q << 30) | (opcode << 12) | (size << 10);
                        let mut case = Case::new(op | 31, DATA + 4096 - completed * width, level, 0);
                        case.capture_first = 31;
                        let mut fixture = prepared(&case)?;
                        for offset in 0..completed * width {
                            fixture.machine.store(case.address + offset, 1, 0x80 + offset)?;
                        }
                        let captured = finish(&mut fixture)?;
                        assert_eq!(captured.syndrome & 63, 7);
                        assert_eq!(captured.return_pc, fixture.target);
                        assert_eq!(captured.base, case.address);
                        let lanes = (8 << q) / width;
                        let mut expected = [VECTOR; 2];
                        for index in 0..completed {
                            let reg = if fields == 1 {
                                index / lanes
                            } else {
                                index % u64::from(fields)
                            } as usize;
                            let lane = if fields == 1 {
                                index % lanes
                            } else {
                                index / u64::from(fields)
                            } as usize;
                            if reg < 2 {
                                if q == 0 {
                                    expected[reg][8..].fill(0);
                                }
                                for byte in 0..width as usize {
                                    expected[reg][lane * width as usize + byte] =
                                        0x80 + (index * width) as u8 + byte as u8;
                                }
                            }
                        }
                        assert_eq!(
                            captured.vectors, expected,
                            "q={q} fields={fields} size={size} completed={completed}"
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn structure_later_page_store_fault_keeps_completed_memory_without_writeback() -> Result<(), FixtureError> {
    for q in [0_u32, 1] {
        for (fields, opcode) in [(1, 2), (2, 8), (3, 4), (4, 0)] {
            for size in 0..=3 {
                if q == 0 && size == 3 && fields != 1 {
                    continue;
                }
                let width = 1_u64 << size;
                let completed = 3_u64;
                let op = 0x0c9f_005f | (q << 30) | (opcode << 12) | (size << 10);
                let mut case = Case::new(op, DATA + 4096 - completed * width, Level::El1, 0);
                case.capture_first = 31;
                let mut fixture = prepared(&case)?;
                let captured = finish(&mut fixture)?;
                assert_eq!(captured.syndrome & 127, 0x47);
                assert_eq!(captured.return_pc, fixture.target);
                assert_eq!(captured.base, case.address);
                assert_eq!(captured.vectors, [VECTOR; 2]);
                assert_eq!(
                    bytes(&mut fixture.machine, case.address, (completed * width) as usize)?,
                    vec![0x5a; (completed * width) as usize]
                );
            }
        }
    }
    Ok(())
}
