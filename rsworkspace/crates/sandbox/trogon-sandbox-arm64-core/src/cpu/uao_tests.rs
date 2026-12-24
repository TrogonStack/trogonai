use crate::{Fault, Machine};

const MSR_UAO_X0: u32 = 0xd518_4280;
const MRS_X1_UAO: u32 = 0xd538_4281;

fn execute(machine: &mut Machine, instruction: u32) -> Result<(), Fault> {
    machine.physical_write(machine.cpu.pc, 4, u64::from(instruction))?;
    machine.instruction()
}

#[test]
fn uao_round_trips_through_system_registers_and_checkpoints() -> Result<(), Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    machine.cpu.regs[0] = u64::MAX;
    execute(&mut machine, MSR_UAO_X0)?;
    execute(&mut machine, MRS_X1_UAO)?;
    assert_eq!(machine.cpu.regs[1], 1 << 23);

    let checkpoint = machine.snapshot();
    let mut restored = Machine::restore(&checkpoint)?;
    restored.cpu.regs[0] = 0;
    execute(&mut restored, MSR_UAO_X0)?;
    execute(&mut restored, MRS_X1_UAO)?;
    assert_eq!(restored.cpu.regs[1], 0);
    Ok(())
}
