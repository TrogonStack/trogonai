use crate::{Fault, Machine, processor_mode::Mode};

const MSR_FPCR_X0: u32 = 0xd51b_4400;
const MSR_FPSR_X0: u32 = 0xd51b_4420;
const MRS_X1_FPCR: u32 = 0xd53b_4401;
const MRS_X1_FPSR: u32 = 0xd53b_4421;

fn machine(mode: Mode, fpen: u64) -> Result<Machine, Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    machine.cpu.select_mode(mode);
    machine.cpu.cpacr = fpen << 20;
    machine.cpu.vbar = machine.base;
    Ok(machine)
}

fn execute(machine: &mut Machine, instruction: u32) -> Result<(), Fault> {
    machine.physical_write(machine.cpu.pc, 4, u64::from(instruction))?;
    machine.instruction()
}

#[test]
fn accessible_fp_registers_mask_reserved_bits_and_survive_restore() -> Result<(), Fault> {
    for (mode, fpen) in [(Mode::User, 3), (Mode::KernelHandler, 1), (Mode::KernelHandler, 3)] {
        let mut vm = machine(mode, fpen)?;
        vm.cpu.regs[0] = u64::MAX;
        execute(&mut vm, MSR_FPCR_X0)?;
        execute(&mut vm, MSR_FPSR_X0)?;
        let checkpoint = vm.snapshot();
        for mut vm in [vm, Machine::restore(&checkpoint)?] {
            execute(&mut vm, MRS_X1_FPCR)?;
            assert_eq!(vm.cpu.regs[1], 0x07c0_0000);
            execute(&mut vm, MRS_X1_FPSR)?;
            assert_eq!(vm.cpu.regs[1], 0x0800_009f);
            vm.cpu.regs[0] = 0;
            execute(&mut vm, MSR_FPSR_X0)?;
            execute(&mut vm, MRS_X1_FPSR)?;
            assert_eq!(vm.cpu.regs[1], 0);
            execute(&mut vm, MRS_X1_FPCR)?;
            assert_eq!(vm.cpu.regs[1], 0x07c0_0000);
        }
    }
    Ok(())
}

#[test]
fn disabled_fp_system_register_access_takes_the_fp_exception() -> Result<(), Fault> {
    for (mode, fpen) in [
        (Mode::User, 0),
        (Mode::User, 1),
        (Mode::User, 2),
        (Mode::KernelHandler, 0),
        (Mode::KernelHandler, 2),
    ] {
        for op in [MSR_FPCR_X0, MSR_FPSR_X0, MRS_X1_FPCR, MRS_X1_FPSR] {
            let mut vm = machine(mode, fpen)?;
            vm.cpu.regs[0] = u64::MAX;
            vm.cpu.regs[1] = 0x1234;
            let pc = vm.cpu.pc;
            execute(&mut vm, op)?;
            assert_eq!(vm.cpu.elr, pc);
            assert_eq!(vm.cpu.esr, (7 << 26) | (1 << 25));
            assert_eq!(vm.cpu.pc, vm.base + if mode.is_user() { 0x400 } else { 0x200 });
            assert_eq!(vm.cpu.regs[1], 0x1234);
            vm.cpu.cpacr = 3 << 20;
            for read in [MRS_X1_FPCR, MRS_X1_FPSR] {
                execute(&mut vm, read)?;
                assert_eq!(vm.cpu.regs[1], 0);
            }
        }
    }
    Ok(())
}
