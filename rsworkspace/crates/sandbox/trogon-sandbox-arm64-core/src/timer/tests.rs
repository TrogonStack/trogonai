use crate::{Machine, gic, processor_mode::Mode, timer_state::Timer};

#[test]
fn timer_status_compares_the_unsigned_counter_even_while_masked() {
    let timer = Timer {
        compare: u64::MAX,
        control: 3,
    };
    assert_eq!(timer.status(0), 3);
    assert_eq!(timer.status(u64::MAX), 7);
}

#[test]
fn virtual_timer_deadline_reaches_the_cpu_as_an_fiq() -> Result<(), crate::Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;

    machine.gic.write_mmio(gic::REDISTRIBUTOR + 0x14, 4, 0)?;
    machine.gic.write_mmio(gic::DISTRIBUTOR, 4, 3)?;
    assert!(machine.gic.write_sys(0xd518ccc0, 1));
    assert!(machine.gic.write_sys(0xd518cce0, 1));
    assert!(machine.gic.write_sys(0xd5184600, 0xff));
    machine
        .gic
        .write_mmio(gic::REDISTRIBUTOR + 0x10000 + 0x100, 4, 1 << 27)?;
    assert!(machine.gic.write_sys(0xd518cbe0, (3 << 24) | 1));

    machine.cpu.timers[1].compare = machine.cpu.counter();
    machine.cpu.timers[1].control = 1;
    machine.sync_interrupt_lines();
    assert!(machine.gic.fiq_pending());

    machine.cpu.vbar = 0x4000_1000;
    machine.cpu.mode = Mode::KernelThread;
    for offset in (0..64).step_by(4) {
        machine.physical_write(machine.cpu.vbar + 0x100 + offset, 4, 0xd503_201f)?;
        machine.physical_write(machine.cpu.pc + offset, 4, 0xd503_201f)?;
    }
    machine.cpu.daif = 0;
    let interrupted_pc = machine.cpu.pc;
    machine.instruction()?;
    assert_eq!(machine.cpu.elr, interrupted_pc);
    assert_eq!(machine.cpu.pc, machine.cpu.vbar + 0x100 + 4);
    Ok(())
}

#[test]
fn virtual_timer_sysregs_program_the_deadline() -> Result<(), crate::Fault> {
    fn execute(machine: &mut Machine, instruction: u32) -> Result<(), crate::Fault> {
        machine.physical_write(machine.cpu.pc, 4, u64::from(instruction))?;
        machine.instruction()
    }

    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    let before = machine.cpu.counter();
    machine.cpu.regs[8] = 10;
    execute(&mut machine, 0xd51b_e308)?; // msr CNTV_TVAL_EL0, x8
    assert_eq!(machine.cpu.timers[1].compare, before + 10);
    assert_eq!(machine.cpu.timers[0].compare, 0);

    machine.cpu.regs[8] = 1;
    execute(&mut machine, 0xd51b_e328)?; // msr CNTV_CTL_EL0, x8
    assert_eq!(machine.cpu.timers[1].control, 1);
    assert_eq!(machine.cpu.timers[0].control, 0);
    Ok(())
}
