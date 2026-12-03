use trogon_sandbox_arm64_core::{Fault, Machine};

fn boot(code: &[u32]) -> Result<Machine, Fault> {
    let mut bytes = vec![0_u8; 64];
    bytes[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    bytes[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    bytes[56..60].copy_from_slice(b"ARM\x64");
    for op in code {
        bytes.extend(op.to_le_bytes());
    }
    Machine::boot(&bytes, 1)
}

fn step(machine: &mut Machine, count: usize) -> Result<(), Fault> {
    for _ in 0..count {
        machine.instruction()?;
    }
    Ok(())
}

#[test]
fn interrupt_status_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    let code = [0xd538_c108, 0xd283_0001, 0xf2a8_0001, 0xf900_0028];
    let mut machine = boot(&code)?;
    step(&mut machine, code.len() + 1)?;
    assert_eq!(machine.load(0x4000_1800, 8)?, 0);
    Ok(())
}

#[test]
fn interrupt_status_reflects_masked_gic_irq_fiq_eligibility_and_restored_timer_state() -> Result<(), Fault> {
    for group1 in [false, true] {
        for (line, distributor, priority, eligible) in [
            (true, true, 255, true),
            (false, true, 255, false),
            (true, false, 255, false),
            (true, true, 0, false),
        ] {
            let code = [
                0xd280_0001 | (priority << 5),
                0xd518_4601,
                0xd280_0021,
                0xd518_ccc1,
                0xd518_cce1,
                0xd51b_e25f,
                0xd51b_e221,
                0xd538_c108,
                0xd283_0001,
                0xf2a8_0001,
                0xf900_0028,
                0xd51b_e23f,
                0xd538_c108,
                0xf900_0428,
            ];
            let mut machine = boot(&code)?;
            machine.store(0x080a_0014, 4, 0)?;
            machine.store(0x0800_0000, 4, if distributor { 3 } else { 0 })?;
            machine.store(0x080b_0080, 4, if group1 { 1 << 30 } else { 0 })?;
            machine.store(0x080b_0100, 4, if line { 1 << 30 } else { 0 })?;
            step(&mut machine, 8)?;
            let checkpoint = machine.snapshot();
            for mut machine in [machine, Machine::restore(&checkpoint)?] {
                step(&mut machine, code.len() - 7)?;
                let expected = if eligible {
                    if group1 { 1 << 7 } else { 1 << 6 }
                } else {
                    0
                };
                assert_eq!(machine.load(0x4000_1800, 8)?, expected);
                assert_eq!(machine.load(0x4000_1808, 8)?, 0);
            }
        }
    }
    Ok(())
}

#[test]
fn interrupt_status_remains_pending_when_unmasked_irq_enters_its_handler() -> Result<(), Fault> {
    let code = [
        0xd2a8_0004,
        0xd518_c004,
        0xd280_1fe1,
        0xd518_4601,
        0xd280_0021,
        0xd518_cce1,
        0xd51b_e25f,
        0xd51b_e221,
        0xd503_42ff,
        0xd503_201f,
    ];
    let mut machine = boot(&code)?;
    machine.store(0x080a_0014, 4, 0)?;
    machine.store(0x0800_0000, 4, 3)?;
    machine.store(0x080b_0080, 4, 1 << 30)?;
    machine.store(0x080b_0100, 4, 1 << 30)?;
    let handler = [0xd538_c108_u32, 0xd283_0001, 0xf2a8_0001, 0xf900_0028];
    for (index, op) in handler.iter().enumerate() {
        machine.store(0x4000_0280 + index as u64 * 4, 4, u64::from(*op))?;
    }
    step(&mut machine, 10 + handler.len())?;
    assert_eq!(machine.load(0x4000_1800, 8)?, 1 << 7);
    Ok(())
}

#[test]
fn interrupt_status_is_read_only_and_undefined_at_el0() -> Result<(), Fault> {
    let op = 0xd538_c108;
    let code = [0x1000_0084, 0xd518_4024, 0xd518_401f, 0xd69f_03e0, op];
    let mut machine = boot(&code)?;
    step(&mut machine, 5)?;
    assert!(matches!(machine.instruction(), Err(Fault::Instruction { op: fault, pc: 0x4000_1050 }) if fault == op));
    let mut machine = boot(&[0xd518_c108])?;
    machine.instruction()?;
    assert!(matches!(
        machine.instruction(),
        Err(Fault::Instruction { op: 0xd518_c108, .. })
    ));
    Ok(())
}
