use super::*;

#[test]
fn earlier_snapshots_restore_new_system_registers_to_reset_values() -> Result<(), Fault> {
    let machine = Machine {
        cpu: Cpu {
            csselr: 3,
            os_lock: false,
            fpcr: Cpu::FPCR_MASK,
            fpsr: Cpu::FPSR_MASK,
            event: true,
            uao: true,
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
        board_clock: Default::default(),
        clone_gate: Default::default(),
    };
    let current = machine.snapshot();
    let restored = Machine::restore(&current)?;
    assert_eq!(restored.cpu.csselr, 3);
    assert!(!restored.cpu.os_lock);

    assert_eq!(restored.cpu.fpcr, Cpu::FPCR_MASK);
    assert_eq!(restored.cpu.fpsr, Cpu::FPSR_MASK);
    assert!(restored.cpu.event);
    assert!(restored.cpu.uao);
    let mut previous = current;
    let uao_state = previous.len() - 8;
    let mut invalid_uao = previous.clone();
    invalid_uao[uao_state..].copy_from_slice(&2_u64.to_le_bytes());
    assert!(matches!(Machine::restore(&invalid_uao), Err(Fault::Snapshot)));
    let wait_state = uao_state - 8;
    for invalid in [1_u64, 2] {
        let mut bad_wait = previous.clone();
        bad_wait[wait_state..uao_state].copy_from_slice(&invalid.to_le_bytes());
        assert!(matches!(Machine::restore(&bad_wait), Err(Fault::Snapshot)));
    }
    previous.truncate(wait_state);
    previous[..8].copy_from_slice(b"TRGARM22");
    let restored = Machine::restore(&previous)?;
    assert!(restored.cpu.event);
    assert!(restored.cpu.wait_kind == WaitKind::Interrupt);
    let event_state = previous.len() - 8;
    let mut invalid_event = previous.clone();
    invalid_event[event_state..].copy_from_slice(&2_u64.to_le_bytes());
    assert!(matches!(Machine::restore(&invalid_event), Err(Fault::Snapshot)));
    previous.truncate(event_state);
    previous[..8].copy_from_slice(b"TRGARM21");
    let restored = Machine::restore(&previous)?;
    assert!(!restored.cpu.event);
    assert_eq!(restored.cpu.fpcr, Cpu::FPCR_MASK);
    assert_eq!(restored.cpu.fpsr, Cpu::FPSR_MASK);
    let fp_state = previous.len() - 16;
    for offset in [fp_state, fp_state + 8] {
        let mut invalid = previous.clone();
        invalid[offset + 7] = 0x80;
        assert!(matches!(Machine::restore(&invalid), Err(Fault::Snapshot)));
    }
    previous.truncate(fp_state);
    previous[..8].copy_from_slice(b"TRGARM20");
    let restored = Machine::restore(&previous)?;
    assert_eq!(restored.cpu.fpcr, 0);
    assert_eq!(restored.cpu.fpsr, 0);

    previous.truncate(previous.len() - 8);
    previous[..8].copy_from_slice(b"TRGARM19");
    assert!(Machine::restore(&previous)?.gpu.is_none());
    previous.truncate(previous.len() - 8 - machine.net.snapshot().len());
    previous[..8].copy_from_slice(b"TRGARM18");
    assert_eq!(Machine::restore(&previous)?.net.snapshot(), machine.net.snapshot());
    previous.truncate(previous.len() - machine.uart.state().len() * 8);
    previous[..8].copy_from_slice(b"TRGARM17");
    assert_eq!(Machine::restore(&previous)?.uart.state(), machine.uart.state());
    previous.truncate(previous.len() - 16 - machine.gic.encode().len());
    previous[..8].copy_from_slice(b"TRGARM16");
    assert_eq!(Machine::restore(&previous)?.cpu.idle_ticks, 0);
    previous.truncate(previous.len() - 8 - machine.block.snapshot().len());
    previous[..8].copy_from_slice(b"TRGARM15");
    assert_eq!(Machine::restore(&previous)?.block.snapshot(), machine.block.snapshot());
    let selector = 8 + 19 * 8;
    previous[..8].copy_from_slice(b"TRGARM14");
    previous.drain(selector + 208..selector + 216);
    assert_eq!(Machine::restore(&previous)?.cpu.translation.par, 0);
    previous[..8].copy_from_slice(b"TRGARM13");
    previous[selector + 56..selector + 64].copy_from_slice(&0u64.to_le_bytes());
    assert!(!Machine::restore(&previous)?.cpu.mode.uses_sp0());
    previous[..8].copy_from_slice(b"TRGARM12");
    previous.drain(selector + 200..selector + 208);
    assert!(!Machine::restore(&previous)?.cpu.pan);
    previous[..8].copy_from_slice(b"TRGARM11");
    previous.drain(selector + 120..selector + 200);
    assert_eq!(Machine::restore(&previous)?.cpu.debug.monitor, 0);
    previous[..8].copy_from_slice(b"TRGARM10");
    previous.drain(selector + 104..selector + 120);
    assert!(Machine::restore(&previous)?.cpu.reservation.is_none());
    previous[..8].copy_from_slice(b"TRGARM09");
    previous.drain(selector + 64..selector + 104);
    assert_eq!(Machine::restore(&previous)?.cpu.cntkctl, 0);
    previous[..8].copy_from_slice(b"TRGARM08");
    previous.drain(selector + 48..selector + 64);
    assert!(!Machine::restore(&previous)?.cpu.mode.uses_sp0());
    previous[..8].copy_from_slice(b"TRGARM07");
    previous.drain(selector + 16..selector + 48);
    assert!(!Machine::restore(&previous)?.cpu.os_lock);
    previous[..8].copy_from_slice(b"TRGARM06");
    previous.drain(selector + 8..selector + 16);
    let restored = Machine::restore(&previous)?;
    assert_eq!(restored.cpu.csselr, 3);
    assert!(restored.cpu.os_lock);

    previous[..8].copy_from_slice(b"TRGARM05");
    previous.drain(selector..selector + 8);
    let restored = Machine::restore(&previous)?;
    assert_eq!(restored.cpu.csselr, 0);
    assert!(restored.cpu.os_lock);
    Ok(())
}
