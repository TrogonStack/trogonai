mod reference;

use super::*;
use crate::Access;

fn machine(op: u32, sample: u32) -> Result<Machine, Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut vm = Machine::boot(&image, 1)?;
    vm.physical_write(vm.cpu.pc, 4, u64::from(op))?;
    for (index, register) in vm.cpu.regs.iter_mut().enumerate() {
        *register = match (sample as usize + index) % 8 {
            0 => 0,
            1 => u64::MAX,
            2 => 1 << 63,
            3 => 1 << 31,
            4 => 31,
            5 => 32,
            6 => 63,
            _ => 0x1234_5678_9abc_def0_u64.rotate_left(sample & 63),
        };
    }
    vm.cpu.sp = 0x4008_0000;
    vm.cpu.alternate_sp = 0x4009_0000;
    vm.cpu.flags = (sample & 15) as u8;
    vm.cpu.retired = if sample & 16 == 0 { u64::from(sample) } else { u64::MAX };
    vm.cpu.cntkctl = 4 | (((sample & 7) as u16) << 4);
    vm.cpu.mode = if sample & 1 == 0 {
        Mode::KernelHandler
    } else {
        Mode::User
    };
    Ok(vm)
}

fn same_outcome(actual: Result<(), Fault>, expected: Result<(), Fault>) -> bool {
    match (actual, expected) {
        (Ok(()), Ok(())) => true,
        (Err(Fault::Instruction { pc: a, op: x }), Err(Fault::Instruction { pc: b, op: y })) => (a, x) == (b, y),
        (Err(Fault::Address(a)), Err(Fault::Address(b))) | (Err(Fault::SystemTrap(a)), Err(Fault::SystemTrap(b))) => {
            a == b
        }
        (
            Err(Fault::Translation {
                address: a,
                access: x,
                fsc: c,
            }),
            Err(Fault::Translation {
                address: b,
                access: y,
                fsc: d,
            }),
        ) => (a, x, c) == (b, y, d),
        (Err(Fault::Debug { address: a, access: x }), Err(Fault::Debug { address: b, access: y })) => (a, x) == (b, y),
        (Err(Fault::SoftwareStep), Err(Fault::SoftwareStep))
        | (Err(Fault::Image), Err(Fault::Image))
        | (Err(Fault::Snapshot), Err(Fault::Snapshot))
        | (Err(Fault::Device), Err(Fault::Device)) => true,
        _ => false,
    }
}

fn compare(mut actual: Machine) -> Result<(), Fault> {
    let initial = actual.snapshot();
    let mut expected = Machine::restore(&initial)?;
    assert_eq!(actual.snapshot(), expected.snapshot());
    let result = actual.execute();
    let reference = expected.execute_reference();
    assert!(
        same_outcome(result, reference),
        "differential outcome: {:?}",
        (result, reference)
    );
    assert_eq!(actual.snapshot(), expected.snapshot());
    Ok(())
}

#[test]
fn six_families_match_canonical_complete_state_and_faults() -> Result<(), Fault> {
    let mut count = 0;
    for sf in [0, 1 << 31] {
        for sample in 0..128_u32 {
            let rd = sample & 31;
            let rn = (sample.wrapping_mul(7) + (sample >> 5)) & 31;
            let rm = (sample.wrapping_mul(13) + (sample >> 5)) & 31;
            let regs = rd | (rn << 5) | (rm << 16);
            let immediate_regs = regs | ((sample & 1) << 21);
            let shift = [0, 1, 31, 32, 63][sample as usize % 5];
            let opc = (sample >> 3) & 3;
            let n = (sample >> 5) & 1;
            for op in [
                0x1ac0_2000 | sf | regs | ((sample & 3) << 10),
                0x1300_0000 | sf | (opc << 29) | (n << 22) | immediate_regs | (shift << 10),
                0x1200_0000 | sf | (opc << 29) | (n << 22) | immediate_regs | (shift << 10),
                0x1380_0000 | sf | (n << 22) | regs | (shift << 10),
                0x1100_0000 | sf | ((sample & 3) << 29) | ((sample & 1) << 22) | (sample << 10) | (rn << 5) | rd,
                0x0b00_0000 | sf | ((sample & 3) << 29) | (((sample >> 2) & 3) << 22) | regs | (shift << 10),
                0x0a00_0000
                    | sf
                    | ((sample & 3) << 29)
                    | (((sample >> 2) & 3) << 22)
                    | ((sample & 1) << 21)
                    | regs
                    | (shift << 10),
            ] {
                compare(machine(op, sample)?)?;
                count += 1;
            }
        }
    }
    assert_eq!(count, 1792);
    Ok(())
}

#[test]
fn fallback_neighbors_and_fixed_random_opcodes_match_canonical() -> Result<(), Fault> {
    let mut count = 0;
    for (sample, op) in [
        0xd503_201f,
        0xd503_205f,
        0xd503_207f,
        0xd503_209f,
        0xd503_20bf,
        0xd53b_4200,
        0xd51b_4200,
        0xd538_4100,
        0xd518_4100,
        0xd538_0000,
        0xd69f_03e0,
        0x1400_0000,
        0xf940_0000,
        0xf900_0000,
        0xffff_ffff,
        0xd508_751f,
        0xd500_409f,
        0xd500_40bf,
        0xd503_3fdf,
    ]
    .into_iter()
    .enumerate()
    {
        compare(machine(op, sample as u32)?)?;
        count += 1;
    }
    let mut bits = 0x6a09_e667_u32;
    for sample in 0..512 {
        bits ^= bits << 13;
        bits ^= bits >> 17;
        bits ^= bits << 5;
        compare(machine(bits, sample)?)?;
        count += 1;
    }
    for family in [
        0x1ac0_2000_u32,
        0x1300_0000,
        0x1200_0000,
        0x1380_0000,
        0x1100_0000,
        0x0b00_0000,
        0x0a00_0000,
    ] {
        for bit in 0..32 {
            compare(machine(family ^ (1 << bit), bit)?)?;
            count += 1;
        }
    }
    assert_eq!(count, 755);
    Ok(())
}

#[test]
fn routing_preserves_fetch_debug_step_and_retirement_order() -> Result<(), Fault> {
    let op = 0x9100_0421;
    let mut step = machine(op, 0)?;
    step.cpu.debug.monitor = 1 | (1 << 13);
    step.cpu.daif = 0;
    let before = step.snapshot();
    assert!(matches!(step.execute(), Err(Fault::SoftwareStep)));
    assert_eq!(step.snapshot(), before);
    compare(step)?;
    let mut stepped = machine(op, 0)?;
    stepped.cpu.debug.monitor = 1 | (1 << 13);
    stepped.cpu.daif = 0;
    stepped.cpu.single_step = true;
    stepped.cpu.retired = 0;
    stepped.cpu.cntkctl = 4;
    let pc = stepped.cpu.pc;
    stepped.execute()?;
    assert_eq!(
        (
            stepped.cpu.pc,
            stepped.cpu.retired,
            stepped.cpu.single_step,
            stepped.cpu.event
        ),
        (pc + 4, 1, false, true)
    );
    let mut stepped = machine(op, 0)?;
    stepped.cpu.debug.monitor = 1 | (1 << 13);
    stepped.cpu.daif = 0;
    stepped.cpu.single_step = true;
    compare(stepped)?;
    let mut debug = machine(op, 0)?;
    debug.cpu.daif = 0;
    debug.cpu.debug.monitor = (1 << 15) | (1 << 13);
    debug.cpu.debug.breakpoints[0].value = debug.cpu.pc;
    debug.cpu.debug.breakpoints[0].control = 3;
    let before = debug.snapshot();
    assert!(matches!(
        debug.execute(),
        Err(Fault::Debug {
            access: Access::Execute,
            ..
        })
    ));
    assert_eq!(debug.snapshot(), before);
    compare(debug)?;
    let mut denied = machine(op, 0)?;
    let root = denied.base + 4096;
    let middle = denied.base + 8192;
    let leaf = denied.base + 12288;
    let code = denied.base + 16384;
    denied.physical_write(root, 8, middle | 3)?;
    denied.physical_write(middle, 8, leaf | 3)?;
    denied.physical_write(leaf, 8, code | 0x403 | (1 << 53))?;
    denied.physical_write(code, 4, u64::from(op))?;
    denied.cpu.translation.ttbr[0] = root;
    denied.cpu.translation.tcr = 25;
    denied.cpu.translation.mair = 0xff;
    denied.cpu.sctlr = 1;
    denied.cpu.pc = 0;
    let before = denied.snapshot();
    assert!(matches!(
        denied.execute(),
        Err(Fault::Translation {
            access: Access::Execute,
            ..
        })
    ));
    assert_eq!(denied.snapshot(), before);
    compare(denied)?;
    let mut system = machine(0xd518_1000, 1)?;
    let before = system.snapshot();
    assert!(matches!(system.execute(), Err(Fault::SystemTrap(_))));
    assert_eq!(system.snapshot(), before);
    compare(system)?;
    Ok(())
}
