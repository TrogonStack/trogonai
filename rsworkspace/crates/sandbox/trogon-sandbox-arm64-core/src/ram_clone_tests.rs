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
