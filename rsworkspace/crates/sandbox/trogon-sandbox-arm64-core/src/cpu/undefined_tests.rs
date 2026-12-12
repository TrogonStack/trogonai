use super::*;

#[test]
fn permanently_undefined_instructions_take_the_uncategorized_exception() -> Result<(), Fault> {
    for op in [0x0000_0000_u32, 0x0000_ffff, 0xe7ff_defe, 0xe7ff_deff] {
        for (mode, vector_offset) in [
            (Mode::KernelThread, 0x000),
            (Mode::KernelHandler, 0x200),
            (Mode::User, 0x400),
        ] {
            let mut image = [0; 64];
            image[56..60].copy_from_slice(b"ARM\x64");
            let mut machine = Machine::boot(&image, 1)?;
            machine.physical_write(machine.cpu.pc, 4, u64::from(op))?;
            machine.cpu.mode = mode;
            machine.cpu.vbar = 0x4000_0000;
            let fault_pc = machine.cpu.pc;
            machine.instruction()?;
            assert_eq!(
                machine.cpu.elr, fault_pc,
                "ELR for {op:#010x} at offset {vector_offset:#x}"
            );
            assert_eq!(
                machine.cpu.esr,
                1 << 25,
                "ESR for {op:#010x} at offset {vector_offset:#x}"
            );
            assert_eq!(
                machine.cpu.pc,
                0x4000_0000 + vector_offset,
                "PC for {op:#010x} at offset {vector_offset:#x}"
            );
            assert!(machine.cpu.mode == Mode::KernelHandler);
            assert_eq!(machine.cpu.daif, 0xf);
        }
    }
    Ok(())
}
