use super::*;

#[test]
fn disk_only_snapshot_mode_excludes_ram_and_cpu_state() -> Result<(), Fault> {
    let mut kernel = [0_u8; 64];
    kernel[16..24].copy_from_slice(&64_u64.to_le_bytes());
    kernel[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&kernel, 1)?;
    machine.attach_read_only_disk(8192, 4096, 0, &[0])?;
    machine.ram[128..144].copy_from_slice(b"private-ram-only");
    machine.cpu.regs[0] = 0x1234;
    STATE.with_borrow_mut(|state| state.machine = Some(machine));

    assert_eq!(vm_save_snapshot(2), 0, "disk-only capture is currently refused");
    STATE.with_borrow(|state| {
        assert_eq!(&state.checkpoint[..8], b"TRGDSK01");
        assert_eq!(state.checkpoint.len(), 20);
        assert!(!state.checkpoint.windows(16).any(|bytes| bytes == b"private-ram-only"));
        assert_eq!(state.machine.as_ref().map(|machine| machine.cpu.regs[0]), Some(0x1234));
    });
    vm_destroy();
    Ok(())
}
