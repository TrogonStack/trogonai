use crate::{Fault, Machine, board_clock::BoardClockSource, cpu::Cpu};

fn kernel() -> Vec<u8> {
    let mut kernel = [0_u8; 64];
    kernel[16..24].copy_from_slice(&64_u64.to_le_bytes());
    kernel[56..60].copy_from_slice(b"ARM\x64");
    kernel.to_vec()
}

fn boot_with(seed: &[u8]) -> Result<Machine, Fault> {
    let mut machine = Machine::boot(&kernel(), 1)?;
    machine.boot_data(&[0], false, b"", seed, 64)?;
    Ok(machine)
}

fn darwin_seed() -> [u8; 288] {
    let mut seed = [0_u8; 288];
    seed[..32].fill(0x11);
    seed[32..].fill(0x22);
    seed
}

fn read_cntfrq(machine: &mut Machine) -> Result<u64, Fault> {
    machine.physical_write(machine.cpu.pc, 4, 0xd53b_e000)?;
    machine.instruction()?;
    Ok(machine.cpu.regs[0])
}

fn quiet_darwin_machine() -> Machine {
    Machine {
        cpu: Cpu {
            pc: 0x4000_0000,
            ..Default::default()
        },
        base: 0x4000_0000,
        ram: vec![0; 1024 * 1024],
        instruction_memo: Default::default(),
        input: Default::default(),
        output: Vec::new(),
        disk: None,
        block: Default::default(),
        gic: Default::default(),
        uart: Default::default(),
        net: Default::default(),
        gpu: None,
        board_clock: BoardClockSource::DarwinGenericOneGhz,
        clone_gate: Default::default(),
    }
}

#[test]
fn firmware_boot_keeps_the_legacy_one_megahertz_board_clock() -> Result<(), Fault> {
    let mut machine = Machine::boot(&kernel(), 1)?;
    assert_eq!(read_cntfrq(&mut machine)?, 1_000_000);
    assert!(machine.snapshot().starts_with(b"TRGARM24"));
    Ok(())
}

#[test]
fn linux_cold_boot_keeps_the_legacy_one_megahertz_board_clock() -> Result<(), Fault> {
    let mut machine = boot_with(&[0xA5; 32])?;
    assert_eq!(read_cntfrq(&mut machine)?, 1_000_000);
    assert!(machine.snapshot().starts_with(b"TRGARM24"));
    Ok(())
}

#[test]
fn darwin_cold_boot_selects_the_one_gigahertz_generic_timer() -> Result<(), Fault> {
    let mut machine = boot_with(&darwin_seed())?;
    assert_eq!(read_cntfrq(&mut machine)?, 1_000_000_000);
    let snapshot = machine.snapshot();
    assert!(snapshot.starts_with(b"TRGARM25"));
    let mut restored = Machine::restore(&snapshot)?;
    assert_eq!(read_cntfrq(&mut restored)?, 1_000_000_000);
    assert!(restored.snapshot().starts_with(b"TRGARM25"));
    Ok(())
}

#[test]
fn legacy_snapshots_stay_at_one_megahertz_and_malformed_darwin_clocks_fail_closed() -> Result<(), Fault> {
    let darwin = quiet_darwin_machine();
    let mut snapshot = darwin.snapshot();
    assert!(snapshot.starts_with(b"TRGARM25"));
    let clock = snapshot.len() - 8;
    snapshot[clock..].copy_from_slice(&2_u64.to_le_bytes());
    assert!(matches!(Machine::restore(&snapshot), Err(Fault::Snapshot)));

    let mut legacy = darwin.snapshot();
    let clock = legacy.len() - 8;
    legacy.truncate(clock);
    legacy[..8].copy_from_slice(b"TRGARM24");
    let mut restored = Machine::restore(&legacy)?;
    assert_eq!(read_cntfrq(&mut restored)?, 1_000_000);
    assert!(restored.snapshot().starts_with(b"TRGARM24"));
    Ok(())
}

#[test]
fn darwin_pl011_rx_deadline_converts_through_the_board_clock() -> Result<(), Fault> {
    let mut linux = boot_with(&[0xA5; 32])?;
    linux.uart_write(0x24, 4, 1)?;
    linux.console_input(&[0x41]);
    let linux_deadline = linux.uart.state()[8];

    let mut darwin = boot_with(&darwin_seed())?;
    darwin.uart_write(0x24, 4, 1)?;
    darwin.console_input(&[0x41]);
    let darwin_deadline = darwin.uart.state()[8];

    assert_eq!(linux_deadline, 22);
    assert_eq!(darwin_deadline, 21_334);
    assert_eq!(darwin_deadline, (64 * 1_000_000_000u64).div_ceil(3_000_000));
    Ok(())
}
