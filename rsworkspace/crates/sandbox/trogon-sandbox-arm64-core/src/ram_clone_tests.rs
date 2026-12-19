use crate::{Fault, Machine};

fn guest() -> Result<Machine, Fault> {
    let mut kernel = [0_u8; 64];
    kernel[16..24].copy_from_slice(&64_u64.to_le_bytes());
    kernel[56..60].copy_from_slice(b"ARM\x64");
    let mut m = Machine::boot(&kernel, 1)?;
    m.boot_data(&[0], false, b"-trgclone", &[42; 288], 64)?;
    m.physical_write(m.cpu.pc, 4, 0xd538_fa00)?;
    Ok(m)
}

#[test]
fn only_darwin_kernel_can_poll_for_ram_clones() -> Result<(), Fault> {
    let mut m = guest()?;
    m.cpu.regs[0] = 42;
    m.instruction()?;
    assert_eq!(m.cpu.regs[0], 0);
    assert!(m.cpu.check_system_access(0xd538_fa00).is_ok());
    m.cpu.mode = crate::processor_mode::Mode::User;
    for op in [0xd538_fa00, 0xd538_fa21, 0xd518_fa41] {
        assert!(m.cpu.check_system_access(op).is_err());
    }
    Ok(())
}

fn checkpoint() -> Result<Vec<u8>, Fault> {
    let mut parent = guest()?;
    for (index, instruction) in [
        0xd538_fa21,
        0xd538_fa22,
        0xd538_fa23,
        0xd538_fa24,
        0xd280_0025,
        0xd518_fa45,
    ]
    .into_iter()
    .enumerate()
    {
        parent.physical_write(parent.cpu.pc + (index as u64 + 1) * 4, 4, instruction)?;
    }
    assert!(parent.park_for_clone()?);
    assert_eq!(parent.cpu.regs[0], 0);
    let mut state = parent.try_snapshot()?;
    state[..8].copy_from_slice(b"TRGARM26");
    Ok(state)
}

#[test]
fn two_clones_receive_independent_inputs_without_resetting_the_counter() -> Result<(), Fault> {
    let state = checkpoint()?;
    assert!(Machine::restore(&state).is_err());
    for n in [1_u8, 2] {
        let mut m = Machine::decode_state(&state, true)?;
        let before = m.cpu.counter();
        m.resume_clone(1_800_000_000_000_000 + u64::from(n), zeroize::Zeroizing::new([n; 32]))?;
        assert_eq!(m.cpu.regs[0], 1_800_000_000_000_000 + u64::from(n));
        assert!(m.cpu.regs[1..5].iter().all(|word| *word == u64::from_le_bytes([n; 8])));
        assert_eq!(m.cpu.counter(), before + 6);
        assert!(matches!(m.clone_gate, crate::ram_clone::CloneGate::Ready));
        assert!(!m.clone_register(0xd538_fa21, 1)?);
    }
    Ok(())
}

#[test]
fn refuse_invalid_resume_inputs_and_wrong_instruction_boundary() -> Result<(), Fault> {
    let state = checkpoint()?;
    for (epoch, seed) in [(0, 1), (u64::MAX, 1), (1, 0)] {
        let mut m = Machine::decode_state(&state, true)?;
        assert!(m.resume_clone(epoch, zeroize::Zeroizing::new([seed; 32])).is_err());
    }
    let mut m = Machine::decode_state(&state, true)?;
    m.cpu.pc += 4;
    assert!(m.resume_clone(1, zeroize::Zeroizing::new([1; 32])).is_err());
    Ok(())
}

#[test]
fn refuse_early_acknowledgement_or_return_to_userspace() -> Result<(), Fault> {
    let state = checkpoint()?;
    for op in [0xd518_fa45, 0xd69f_03e0] {
        let mut m = Machine::decode_state(&state, true)?;
        m.physical_write(m.cpu.pc, 4, op)?;
        m.cpu.regs[5] = 1;
        m.cpu.spsr = 0;
        m.cpu.elr = m.cpu.pc + 4;
        assert!(m.resume_clone(1, zeroize::Zeroizing::new([1; 32])).is_err());
    }
    Ok(())
}
