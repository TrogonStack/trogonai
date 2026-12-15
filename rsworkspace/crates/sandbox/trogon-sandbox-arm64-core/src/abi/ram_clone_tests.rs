use super::*;

fn input(bytes: &[u8]) -> Result<(u32, u32), Fault> {
    let len = u32::try_from(bytes.len()).map_err(|_| Fault::Snapshot)?;
    let p = wasm_alloc(len);
    STATE.with_borrow_mut(|s| {
        s.buffers.get_mut(&p).ok_or(Fault::Snapshot)?.copy_from_slice(bytes);
        Ok((p, len))
    })
}

fn snapshot() -> Result<Vec<u8>, Fault> {
    let mut m = prepare_guest()?;
    // An acknowledgement without first consuming the seed must fail.
    m.physical_write(m.cpu.pc + 4, 4, 0xd518_fa45)?;
    m.cpu.regs[5] = 1;
    STATE.with_borrow_mut(|s| s.machine = Some(m));
    assert_eq!(vm_save_snapshot(1), 0);
    let state = STATE.with_borrow(|s| s.checkpoint.clone());
    assert!(state.starts_with(b"TRGARM26"));
    vm_destroy();
    Ok(state)
}

#[test]
fn clone_abi_refuses_unseeded_restore_and_discards_failed_instances() -> Result<(), Fault> {
    let state = snapshot()?;
    for len in [31, 32, 33] {
        let (dp, dn) = input(&[0])?;
        assert_eq!(vm_configure_disk(8192, 4096, 0, dp, dn), 0);
        let (p, n) = input(&state)?;
        assert_ne!(vm_restore_snapshot(p, n), 0);
        let (sp, sn) = input(&vec![7; len])?;
        assert_ne!(vm_restore_clone(p, n, 1_800_000_000_000_000, sp, sn), 0);
        STATE.with_borrow(|s| {
            assert!(s.machine.is_none());
            assert!(
                s.buffers
                    .get(&sp)
                    .is_some_and(|seed| seed.iter().all(|byte| *byte == 0))
            );
        });
        assert_eq!(vm_step_batch(1), 0);
        vm_destroy();
    }
    Ok(())
}

fn prepare_guest() -> Result<Machine, Fault> {
    vm_destroy();
    let mut image = [0_u8; 64];
    image[16..24].copy_from_slice(&64_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    machine.boot_data(&[0], false, b"-trgclone", &[42; 288], 64)?;
    machine.attach_read_only_disk(8192, 4096, 0, &[0])?;
    machine.physical_write(machine.cpu.pc, 4, 0xd538_fa00)?;
    Ok(machine)
}

#[test]
fn managed_template_consumes_a_pristine_boot_before_any_user_instruction() -> Result<(), Fault> {
    let machine = prepare_guest()?;
    STATE.with_borrow_mut(|s| s.machine = Some(machine));
    assert_eq!(vm_save_snapshot(3), 0);
    STATE.with_borrow(|s| assert!(s.checkpoint.starts_with(b"TRGARM26")));
    assert_eq!(vm_step_batch(1), 0);
    assert_ne!(vm_save_snapshot(3), 0);

    let mut used = prepare_guest()?;
    used.cpu.retired = 1;
    STATE.with_borrow_mut(|s| s.machine = Some(used));
    assert_ne!(vm_save_snapshot(3), 0);

    let mut user = prepare_guest()?;
    user.physical_write(user.cpu.pc, 4, 0xd69f_03e0)?;
    user.cpu.elr = user.cpu.pc + 4;
    user.cpu.spsr = 0;
    STATE.with_borrow_mut(|s| s.machine = Some(user));
    assert_ne!(vm_save_snapshot(3), 0);
    assert_eq!(vm_snapshot_len(), 0);
    assert_eq!(vm_step_batch(1), 0);
    vm_destroy();
    Ok(())
}
