use trogon_std::env::{ReadEnv, SystemEnv};

#[path = "support/normal.rs"]
mod common;

use trogon_sandbox_arm64_core::{Fault, Machine};

const TARGET_PC: u64 = 0x4000_1078;
const CAPTURE: u64 = 0x4000_3000;
const DATA: u64 = 0x4000_2000;
const FP_EXCEPTION: u64 = (7 << 26) | (1 << 25);
const SVC_EXCEPTION: u64 = (0x15 << 26) | (1 << 25);
const HANDLER: [u32; 16] = [
    0xd538_4022,
    0xd538_5203,
    0xd2a0_0600,
    0xd518_1040,
    0xd286_0001,
    0xf2a8_0001,
    0xf900_0022,
    0xf900_0423,
    0x3d80_0420,
    0x3d80_0821,
    0xf900_1825,
    0xf900_1c26,
    0xd53b_4427,
    0xf900_2027,
    0xd53b_4407,
    0xf900_2427,
];
const OPERATIONS: [u32; 107] = [
    0x0e21_d820,
    0x4e61_d820,
    0x6e21_d820,
    0x6e22_dc20,
    0x6e62_dc20,
    0x7ea2_d420,
    0x7ee2_d420,
    0x0f02_f600,
    0x4f02_f600,
    0x6f02_f600,
    0x1e2e_1000,
    0x1e6e_1000,
    0x1e3e_1000,
    0x1e7e_1000,
    0x5e21_d820,
    0x5e61_d820,
    0x7e21_d820,
    0x7e61_d820,
    0x1e220020,
    0x1e620020,
    0x9e220020,
    0x9e620020,
    0x1e230020,
    0x1e630020,
    0x9e230020,
    0x9e630020,
    0x1e220c20,
    0x1e22fc20,
    0x1e620c20,
    0x1e62fc20,
    0x1e220425,
    0x1e22f425,
    0x1e620425,
    0x1e62f425,
    0x1e220435,
    0x1e22f435,
    0x1e620435,
    0x1e62f435,
    0x1e22_2028,
    0x1e22_2038,
    0x1e62_2028,
    0x1e62_2038,
    0x1e22_2060,
    0x1e22_2020,
    0x1e22_2030,
    0x1e20_2028,
    0x1e20_2038,
    0x1e62_2020,
    0x1e62_2030,
    0x1e60_2028,
    0x1e60_2038,
    0x1e22_2820,
    0x1e62_2820,
    0x1e22_3820,
    0x1e62_3820,
    0x1e22_0820,
    0x1e62_0820,
    0x1e22_1820,
    0x1e62_1820,
    0x1e21_c020,
    0x1e61_c020,
    0x1e22_c021,
    0x1e62_4021,
    0x1e60_4020,
    0x6ee0_f820,
    0x0e20_5820,
    0x2ea1_6420,
    0x9e66_0026,
    0x4e08_0ca0,
    0x4f00_e640,
    0x4e01_0020,
    0x6e01_0820,
    0x4f7f_0420,
    0x4ee1_4420,
    0x4ec1_3820,
    0x6e31_a820,
    0x4e01_2c26,
    0x9c00_0000,
    0x3dc0_00a0,
    0x3d80_00a0,
    0x3cff_68a0,
    0xad40_04a0,
    0xac81_04a0,
    0x4c40_70a0,
    0x0d40_00a0,
    0x5e18_0420,
    0x2f08_a420,
    0x2e21_0020,
    0x0ea1_9c20,
    0x0ea1_9420,
    0x2ea1_9420,
    0x0ea1_8020,
    0x2ea1_8020,
    0x0ea1_a020,
    0x2ea1_a020,
    0x0ea1_c020,
    0x2ea1_c020,
    0x0ea1_2820,
    0x4ea1_2820,
    0x0ea1_1020,
    0x2ea1_1020,
    0x0ea1_3020,
    0x2ea1_3020,
    0x4ee0_b820,
    0x6ee0_b820,
    0x5ee0_b820,
    0x7ee0_b820,
];

fn prepared(op: u32, user: bool, fpen: u32) -> Result<Machine, Fault> {
    let transition = if user {
        [0x1000_0084, 0xd518_4024, 0xd518_401f, 0xd69f_03e0]
    } else {
        [0xd503_201f; 4]
    };
    let program = [
        0xd2a0_0600,
        0xd518_1040,
        0x9c00_01c0,
        0x9c00_0221,
        0xd2a8_0004,
        0xd518_c004,
        0xd2a8_0005,
        0x9140_08a5,
        0xd2a0_0000 | (fpen << 9),
        0xd518_1040,
        transition[0],
        transition[1],
        transition[2],
        transition[3],
        op,
        0xd400_0001,
    ];
    let mut image = vec![0; 64];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    for instruction in program {
        image.extend(instruction.to_le_bytes());
    }
    image.extend([0xa5; 16]);
    image.extend([0x33; 16]);
    let mut machine = Machine::boot(&image, 1)?;
    for vector in [0x4000_0200, 0x4000_0400] {
        for (offset, instruction) in HANDLER.iter().enumerate() {
            machine.store(vector + offset as u64 * 4, 4, u64::from(*instruction))?;
        }
    }
    for offset in (0..32).step_by(8) {
        machine.store(DATA + offset, 8, 0x5a5a_5a5a_5a5a_5a5a)?;
    }
    common::enable_normal_memory(&mut machine, true)?;
    for _ in 0..15 {
        machine.instruction()?;
    }
    Ok(machine)
}

fn capture(machine: &mut Machine) -> Result<(), Fault> {
    for _ in HANDLER {
        machine.instruction()?;
    }
    Ok(())
}

#[test]
fn denied_fp_and_simd_access_delivers_the_exception_before_any_data_effect() -> Result<(), Fault> {
    for op in OPERATIONS {
        for (user, fpen) in [(false, 0), (false, 2), (true, 0), (true, 1), (true, 2)] {
            let mut machine = prepared(op, user, fpen)?;
            machine.instruction()?;
            capture(&mut machine)?;
            assert_eq!(
                machine.load(CAPTURE, 8)?,
                TARGET_PC,
                "opcode {op:#010x}, user={user}, FPEN={fpen}"
            );
            assert_eq!(machine.load(CAPTURE + 8, 8)?, FP_EXCEPTION);
            for offset in [16, 24] {
                assert_eq!(machine.load(CAPTURE + offset, 8)?, 0xa5a5_a5a5_a5a5_a5a5);
            }
            for offset in [32, 40] {
                assert_eq!(machine.load(CAPTURE + offset, 8)?, 0x3333_3333_3333_3333);
            }
            assert_eq!(machine.load(CAPTURE + 48, 8)?, DATA);
            assert_eq!(machine.load(CAPTURE + 56, 8)?, 0);
            assert_eq!(machine.load(CAPTURE + 64, 8)?, 0);
            assert_eq!(machine.load(CAPTURE + 72, 8)?, 0);
            for offset in (0..32).step_by(8) {
                assert_eq!(machine.load(DATA + offset, 8)?, 0x5a5a_5a5a_5a5a_5a5a);
            }
        }
    }
    Ok(())
}

#[test]
fn permitted_fp_and_simd_access_reaches_the_following_instruction() -> Result<(), Fault> {
    for op in OPERATIONS {
        for (user, fpen) in [(false, 1), (false, 3), (true, 3)] {
            let mut machine = prepared(op, user, fpen)?;
            machine.instruction()?;
            machine.instruction()?;
            capture(&mut machine)?;
            assert_eq!(
                machine.load(CAPTURE, 8)?,
                TARGET_PC + 8,
                "opcode {op:#010x}, user={user}, FPEN={fpen}"
            );
            assert_eq!(machine.load(CAPTURE + 8, 8)?, SVC_EXCEPTION);
        }
    }
    Ok(())
}

#[test]
fn unsupported_and_reserved_encodings_remain_instruction_faults_with_fp_disabled() -> Result<(), Fault> {
    for op in [
        0x2f00_f400,
        0x0f00_fc00,
        0x4f00_fc00,
        0x6f00_fc00,
        0x1eae_1000,
        0x1eee_1000,
        0x9e2e_1000,
        0x3e2e_1000,
        0x1e2e_1020,
        0x1e6e_13e0,
        0x5e79_d820,
        0x7e79_d820,
        0x5ea1_d820,
        0x7ea1_d820,
        0xde21_d820,
        0xfe61_d820,
        0x0e61_d820,
        0x2e61_d820,
        0x2e62_dc20,
        0x5f3f_e420,
        0x7f7f_e420,
        0x1ea22820,
        0x1ee22820,
        0x9e222820,
        0x1ea23820,
        0x1ee23820,
        0x9e223820,
        0x1ea20820,
        0x1ee20820,
        0x9e220820,
        0x1ea21820,
        0x1ee21820,
        0x9e221820,
        0x1ea22020,
        0x1ee22020,
        0x9e222020,
        0x3e222028,
        0x3e222038,
        0x1e222021,
        0x1e222022,
        0x1e222024,
        0x3e222020,
        0x1ea20c20,
        0x1ee20c20,
        0x9e220c20,
        0x3e220c20,
        0x1ea20425,
        0x1ee20425,
        0x9e220425,
        0x3e220425,
        0x1ea20435,
        0x1ee20435,
        0x9e220435,
        0x3e220435,
        0x1ea20020,
        0x1ee20020,
        0x3e220020,
        0x1ea30020,
        0x1ee30020,
        0x3e230020,
        0x9ea20020,
        0x9ee20020,
        0xbe220020,
        0x9ea30020,
        0x9ee30020,
        0xbe230020,
        0x0ee0_f800,
        0x6ee1_6420,
        0x1ee0_4000,
        0x1ea1_c020,
        0x1ee1_c020,
        0x9e21_c020,
        0x1e22_4000,
        0x1e62_c000,
        0x1e23_c020,
        0x1e63_c020,
        0x1ee2_4020,
        0x1ee2_c020,
        0x1ea2_c020,
        0x1ea2_4020,
        0x9e22_c020,
        0x3e22_c020,
        0xdc00_0000,
        0x0e60_5800,
        0x5e00_0400,
        0x5e10_0400,
        0x0f00_a400,
        0x6f40_a400,
        0x6ee1_0020,
        0x4ee1_9c20,
        0x4ee1_9420,
        0x6ee1_9420,
        0x4ee1_8020,
        0x6ee1_a020,
        0x6ee1_c020,
        0x4ee1_2820,
        0x4ee1_1020,
        0x6ee1_3020,
        0x0ee0_b820,
        0x2ee0_b820,
        0x5e20_b820,
        0x5e60_b820,
        0x5ea0_b820,
        0x7e20_b820,
        0x7e60_b820,
        0x7ea0_b820,
    ] {
        for user in [false, true] {
            let mut machine = prepared(op, user, 0)?;
            assert!(matches!(machine.instruction(), Err(Fault::Instruction { op: fault, .. }) if fault == op));
        }
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum CorpusError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("machine failed: {0:?}")]
    Machine(Fault),
    #[error("missing scalar conversion access corpus directory")]
    Directory,
}

impl From<Fault> for CorpusError {
    fn from(value: Fault) -> Self {
        Self::Machine(value)
    }
}

#[test]
#[ignore = "operator-requested complete native/Wasm scalar conversion FPEN state capture"]
fn collect_scalar_conversion_access_states() -> Result<(), CorpusError> {
    let directory = std::path::PathBuf::from(
        SystemEnv
            .var_os("ARM64_SIMD_SCALAR_ACCESS_CORPUS")
            .ok_or(CorpusError::Directory)?,
    );
    std::fs::create_dir(&directory)?;
    let mut manifest = String::new();
    let mut count = 0;
    for op in [0x5e21_d820, 0x5e61_d820, 0x7e21_d820, 0x7e61_d820] {
        for (user, fpen) in [
            (false, 0),
            (false, 2),
            (true, 0),
            (true, 1),
            (true, 2),
            (false, 1),
            (false, 3),
            (true, 3),
        ] {
            let mut machine = prepared(op, user, fpen)?;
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
    std::fs::write(directory.join("cases.tsv"), manifest)?;
    assert_eq!(count, 32);
    Ok(())
}

#[test]
fn every_scalar_float_immediate_decodes_before_fp_access_is_checked() -> Result<(), Fault> {
    for precision in [0, 1 << 22] {
        for imm in 0..256 {
            let op = 0x1e20_1000 | precision | (imm << 13);
            for user in [false, true] {
                let mut machine = prepared(op, user, 0)?;
                machine.instruction()?;
                capture(&mut machine)?;
                assert_eq!(machine.load(CAPTURE, 8)?, TARGET_PC, "op={op:08x}");
                assert_eq!(machine.load(CAPTURE + 8, 8)?, FP_EXCEPTION, "op={op:08x}");
                for offset in [16, 24] {
                    assert_eq!(machine.load(CAPTURE + offset, 8)?, 0xa5a5_a5a5_a5a5_a5a5);
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "operator-requested complete native/Wasm FMOV immediate FPEN state capture"]
fn collect_float_immediate_access_states() -> Result<(), CorpusError> {
    let directory = std::path::PathBuf::from(
        SystemEnv
            .var_os("ARM64_FMOV_ACCESS_CORPUS")
            .ok_or(CorpusError::Directory)?,
    );
    std::fs::create_dir(&directory)?;
    let mut manifest = String::new();
    let mut count = 0;
    for op in [0x1e2e_1000, 0x1e6e_1000, 0x1e3e_1000, 0x1e7e_1000] {
        for (user, fpen) in [
            (false, 0),
            (false, 2),
            (true, 0),
            (true, 1),
            (true, 2),
            (false, 1),
            (false, 3),
            (true, 3),
        ] {
            let mut machine = prepared(op, user, fpen)?;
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
    std::fs::write(directory.join("cases.tsv"), manifest)?;
    assert_eq!(count, 32);
    Ok(())
}
