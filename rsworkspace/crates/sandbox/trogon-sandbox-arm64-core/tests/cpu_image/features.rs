use super::*;

const FEATURE_IDS: [(&str, u32, u64); 20] = [
    ("PFR0", 0xd538_0400, (1 << 24) | 0x11),
    ("PFR1", 0xd538_0420, 0),
    ("PFR2", 0xd538_0440, 0),
    ("ZFR0", 0xd538_0480, 0),
    ("SMFR0", 0xd538_04a0, 0),
    ("FPFR0", 0xd538_04e0, 0),
    ("DFR0", 0xd538_0500, (1 << 20) | (1 << 12) | 6),
    ("DFR1", 0xd538_0520, 0),
    ("DFR2", 0xd538_0540, 0),
    ("AFR0", 0xd538_0580, 0),
    ("AFR1", 0xd538_05a0, 0),
    ("ISAR0", 0xd538_0600, (2 << 20) | (1 << 12) | (1 << 8) | (2 << 4)),
    ("ISAR1", 0xd538_0620, 2 << 20),
    ("ISAR2", 0xd538_0640, 0),
    ("ISAR3", 0xd538_0660, 0),
    ("MMFR0", 0xd538_0700, (15 << 24) | (1 << 20) | 2),
    ("MMFR1", 0xd538_0720, 1 << 20),
    ("MMFR2", 0xd538_0740, 0),
    ("MMFR3", 0xd538_0760, 0),
    ("MMFR4", 0xd538_0780, 0),
];

#[test]
fn unused_feature_id_reads_are_reserved_zero_at_el1() -> Result<(), Fault> {
    for op in [0xd538_046c, 0xd538_04cc] {
        let program = [0x9280_000c, op, 0xd283_0001, 0xf2a8_0001, 0xf900_002c];
        let mut machine = Machine::boot(&image(&program), 1)?;
        for _ in 0..=program.len() {
            machine.instruction()?;
        }
        assert_eq!(machine.load(0x4000_1800, 8)?, 0);
    }
    Ok(())
}

#[test]
fn feature_id_read_region_observes_privilege_read_only_and_encoding_boundaries() -> Result<(), Fault> {
    for crm in 2..=7 {
        for op2 in 0..8 {
            let encoding = 0xd538_0000 | (crm << 8) | (op2 << 5);
            let expected = FEATURE_IDS
                .iter()
                .find(|(_, op, _)| *op == encoding)
                .map_or(0, |(_, _, value)| *value);
            for mode in [0, 4, 5] {
                for register in [0, 12, 31] {
                    let op = encoding | register;
                    let program = [
                        0x9280_0000 | register,
                        0xd280_0005 | (mode << 5),
                        0xd518_4005,
                        0x1000_0064,
                        0xd518_4024,
                        0xd69f_03e0,
                        op,
                        0xd283_0001,
                        0xf2a8_0001,
                        0xf900_0020 | register,
                    ];
                    let mut machine = Machine::boot(&image(&program), 1)?;
                    for _ in 0..7 {
                        machine.instruction()?;
                    }
                    if mode == 0 {
                        assert!(
                            matches!(machine.instruction(), Err(Fault::Instruction { op: fault, pc: 0x4000_1058 }) if fault == op)
                        );
                    } else {
                        for _ in 6..program.len() {
                            machine.instruction()?;
                        }
                        assert_eq!(
                            machine.load(0x4000_1800, 8)?,
                            if register == 31 { 0 } else { expected },
                            "opcode {op:#010x}, mode {mode}"
                        );
                    }
                }
            }
            let op = (encoding & !(1 << 21)) | 12;
            let mut machine = Machine::boot(&image(&[op]), 1)?;
            machine.instruction()?;
            assert!(matches!(machine.instruction(), Err(Fault::Instruction { op: fault, .. }) if fault == op));
        }
    }
    for op in [
        0xd538_002c,
        0xd539_046c,
        0xd53b_046c,
        0xd538_146c,
        0xd538_086c,
        0xd530_046c,
    ] {
        let mut machine = Machine::boot(&image(&[op]), 1)?;
        machine.instruction()?;
        assert!(matches!(machine.instruction(), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}

#[test]
fn named_feature_id_discovery_preserves_the_feature_contract_and_read_only_access() -> Result<(), Fault> {
    for (name, encoding, value) in FEATURE_IDS {
        for register in [0, 8, 12, 30, 31] {
            let op = encoding | register;
            let program = [
                0x9280_0000 | register,
                op,
                0xd283_0001,
                0xf2a8_0001,
                0xf900_0020 | register,
            ];
            let mut machine = Machine::boot(&image(&program), 1)?;
            for _ in 0..=program.len() {
                machine.instruction()?;
            }
            assert_eq!(
                machine.load(0x4000_1800, 8)?,
                if register == 31 { 0 } else { value },
                "{name}, X{register}"
            );
        }
        let op = (encoding & !(1 << 21)) | 12;
        let mut machine = Machine::boot(&image(&[op]), 1)?;
        machine.instruction()?;
        assert!(
            matches!(machine.instruction(), Err(Fault::Instruction { op: fault, .. }) if fault == op),
            "{name} must remain read-only"
        );
    }
    for op in [0xd538_002c, 0xd538_086c, 0xd538_ffec] {
        let mut machine = Machine::boot(&image(&[op]), 1)?;
        machine.instruction()?;
        assert!(matches!(machine.instruction(), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}

#[test]
fn pfr2_read_decodes_the_faulting_kernel_instruction_without_optional_features() -> Result<(), Fault> {
    let program = [0x9280_0008, 0xd538_0448, 0xd283_0001, 0xf2a8_0001, 0xf900_0028];
    let mut machine = Machine::boot(&image(&program), 1)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    assert_eq!(machine.load(0x4000_1800, 8)?, 0);
    Ok(())
}

#[test]
fn pfr1_read_decodes_the_faulting_kernel_instruction_without_optional_features() -> Result<(), Fault> {
    for register in [25_u32, 0, 30, 31] {
        let program = [
            0x9280_0000 | register,
            0xd538_0420 | register,
            0xd283_0001,
            0xf2a8_0001,
            0xf900_0020 | register,
        ];
        let mut machine = Machine::boot(&image(&program), 1)?;
        for _ in 0..=program.len() {
            machine.instruction()?;
        }
        assert_eq!(machine.load(0x4000_1800, 8)?, 0);
    }
    for op in [0xd518_0439, 0xd538_ffec] {
        let mut machine = Machine::boot(&image(&[op]), 1)?;
        machine.instruction()?;
        assert!(matches!(machine.instruction(), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}

#[test]
fn mmfr2_read_decodes_the_faulting_kernel_instruction_without_optional_features() -> Result<(), Fault> {
    for register in [0_u32, 12, 30, 31] {
        let program = [
            0x9280_0000 | register,
            0xd538_0740 | register,
            0xd283_0001,
            0xf2a8_0001,
            0xf900_0020 | register,
        ];
        let mut machine = Machine::boot(&image(&program), 1)?;
        for _ in 0..=program.len() {
            machine.instruction()?;
        }
        assert_eq!(machine.load(0x4000_1800, 8)?, 0);
    }
    Ok(())
}

#[test]
fn feature_id_registers_remain_undefined_at_el0_without_idst() -> Result<(), Fault> {
    for (_, encoding, _) in FEATURE_IDS {
        let op = encoding | 12;
        let program = [0x1000_0084, 0xd518_4024, 0xd518_401f, 0xd69f_03e0, op];
        let mut machine = Machine::boot(&image(&program), 1)?;
        for _ in 0..5 {
            machine.instruction()?;
        }
        assert!(matches!(machine.instruction(), Err(Fault::Instruction { op: fault, pc: 0x4000_1050 }) if fault == op));
    }
    Ok(())
}

#[test]
fn mmfr2_is_read_only_and_does_not_enable_other_system_registers() -> Result<(), Fault> {
    for op in [0xd518_074c, 0xd538_ffec] {
        let mut machine = Machine::boot(&image(&[op]), 1)?;
        machine.instruction()?;
        assert!(matches!(machine.instruction(), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}
