use trogon_sandbox_arm64_core::{Fault, Machine};

fn boot(code: &[u32]) -> Result<Machine, Fault> {
    let mut bytes = vec![0_u8; 64];
    bytes[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    bytes[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    bytes[56..60].copy_from_slice(b"ARM\x64");
    for op in code {
        bytes.extend(op.to_le_bytes());
    }
    Machine::boot(&bytes, 1)
}

fn step(machine: &mut Machine, count: usize) -> Result<(), Fault> {
    for _ in 0..count {
        machine.instruction()?;
    }
    Ok(())
}

fn expected_stream_counters(bit: u32, falling: bool) -> [u64; 2] {
    let mut counter = 2_u64;
    let mut event = false;
    let tick = |counter: &mut u64, event: &mut bool| {
        let previous = *counter;
        *counter += 1;
        let old = previous & (1 << bit) != 0;
        let new = *counter & (1 << bit) != 0;
        *event |= old != new && old == falling;
    };
    tick(&mut counter, &mut event);
    let mut result = [0; 2];
    for (index, value) in result.iter_mut().enumerate() {
        let wait = !event;
        event = false;
        tick(&mut counter, &mut event);
        if wait {
            while !event {
                tick(&mut counter, &mut event);
            }
            event = false;
        }
        *value = counter;
        tick(&mut counter, &mut event);
        if index == 0 {
            for _ in 0..3 {
                tick(&mut counter, &mut event);
            }
        }
    }
    result
}

#[test]
fn counter_event_stream_selects_every_bit_and_direction_across_checkpoint() -> Result<(), Fault> {
    for bit in 0..16 {
        for falling in [false, true] {
            let control = (bit << 4) | (u32::from(falling) << 3) | 4;
            let code = [
                0xd280_0001 | (control << 5),
                0xd518_e101,
                0xd503_205f,
                0xd53b_e042,
                0xd283_0001,
                0xf2a8_0001,
                0xf900_0022,
                0xd503_205f,
                0xd53b_e042,
                0xf900_0422,
            ];
            let mut machine = boot(&code)?;
            step(&mut machine, 3)?;
            let checkpoint = machine.snapshot();
            for mut machine in [machine, Machine::restore(&checkpoint)?] {
                step(&mut machine, code.len() - 2)?;
                let actual = [machine.load(0x4000_1800, 8)?, machine.load(0x4000_1808, 8)?];
                assert_eq!(
                    actual,
                    expected_stream_counters(bit, falling),
                    "bit {bit}, falling {falling}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn disabled_counter_stream_does_not_resume_event_wait() -> Result<(), Fault> {
    let code = [
        0xd280_1e01,
        0xd518_e101,
        0xd503_205f,
        0xd53b_e042,
        0xd283_0001,
        0xf2a8_0001,
        0xf900_0022,
    ];
    let mut machine = boot(&code)?;
    step(&mut machine, 4)?;
    let checkpoint = machine.snapshot();
    for mut machine in [machine, Machine::restore(&checkpoint)?] {
        step(&mut machine, 100)?;
        assert_eq!(machine.load(0x4000_1800, 8)?, 0);
        machine.console_input(b"wake");
        step(&mut machine, 4)?;
        assert_eq!(machine.load(0x4000_1800, 8)?, 4);
    }
    Ok(())
}

#[test]
fn stream_wakes_wfe_before_masked_timer_but_wfi_waits_and_retains_the_event() -> Result<(), Fault> {
    let code = [
        0xd280_1fe1,
        0xd518_4601,
        0xd280_0021,
        0xd518_cce1,
        0xd280_7d02,
        0xd51b_e202,
        0xd51b_e221,
        0xd280_0881,
        0xd518_e101,
        0xd53b_e243,
        0xd503_205f,
        0xd53b_e042,
        0xd283_0001,
        0xf2a8_0001,
        0xf900_0022,
        0xf900_0423,
        0xd503_207f,
        0xd53b_e042,
        0xf900_0822,
        0xd518_e11f,
        0xd51b_e23f,
        0xd503_205f,
        0xd53b_e042,
        0xf900_0c22,
    ];
    let mut machine = boot(&code)?;
    machine.store(0x080a_0014, 4, 0)?;
    machine.store(0x0800_0000, 4, 3)?;
    machine.store(0x080b_0080, 4, 1 << 30)?;
    machine.store(0x080b_0100, 4, 1 << 30)?;
    step(&mut machine, 17)?;
    let checkpoint = machine.snapshot();
    for mut machine in [machine, Machine::restore(&checkpoint)?] {
        step(&mut machine, code.len() - 16)?;
        let first = machine.load(0x4000_1800, 8)?;
        let timer = machine.load(0x4000_1808, 8)?;
        assert_eq!(first, 16);
        assert_eq!(machine.load(0x4000_1810, 8)?, timer);
        assert_eq!(machine.load(0x4000_1818, 8)?, timer + 5);
    }
    Ok(())
}

#[test]
fn local_and_single_pe_global_events_survive_checkpoint_and_are_consumed_once() -> Result<(), Fault> {
    for event in [0xd503_20bf, 0xd503_209f] {
        let code = [
            0xd2a1_2000,
            0x5280_0821,
            event,
            event,
            0xd503_205f,
            0x3900_0001,
            0x5280_0841,
            0xd503_205f,
            0x3900_0001,
        ];
        let mut machine = boot(&code)?;
        step(&mut machine, 5)?;
        let checkpoint = machine.snapshot();
        for mut machine in [machine, Machine::restore(&checkpoint)?] {
            step(&mut machine, 4)?;
            assert_eq!(machine.take_console(), b"A");
            step(&mut machine, 4)?;
            assert!(machine.take_console().is_empty());
            let waiting = machine.snapshot();
            for mut resumed in [machine, Machine::restore(&waiting)?] {
                resumed.console_input(b"wake");
                resumed.instruction()?;
                assert_eq!(resumed.take_console(), b"B");
            }
        }
    }
    Ok(())
}

#[test]
fn local_event_does_not_bypass_wfi_or_get_consumed_by_wfi() -> Result<(), Fault> {
    let code = [
        0xd2a1_2000,
        0x5280_0821,
        0xd503_20bf,
        0xd503_207f,
        0x3900_0001,
        0x5280_0841,
        0xd503_205f,
        0x3900_0001,
    ];
    let mut machine = boot(&code)?;
    step(&mut machine, 8)?;
    assert!(machine.take_console().is_empty());
    machine.console_input(b"wake");
    step(&mut machine, 4)?;
    assert_eq!(machine.take_console(), b"AB");
    Ok(())
}

#[test]
fn empty_event_wait_and_interrupt_wait_wake_for_masked_timer_interrupts() -> Result<(), Fault> {
    for wait in [0xd503_205f, 0xd503_207f] {
        let code = [
            0xd280_1fe1,
            0xd518_4601,
            0xd280_0021,
            0xd518_cce1,
            0xd280_7d02,
            0xd51b_e202,
            0xd51b_e221,
            wait,
            0xd2a1_2000,
            0x5280_0821,
            0x3900_0001,
        ];
        let mut machine = boot(&code)?;
        machine.store(0x080a_0014, 4, 0)?;
        machine.store(0x0800_0000, 4, 3)?;
        machine.store(0x080b_0080, 4, 1 << 30)?;
        machine.store(0x080b_0100, 4, 1 << 30)?;
        step(&mut machine, code.len() + 1)?;
        assert_eq!(machine.take_console(), b"A");
    }
    Ok(())
}

#[test]
fn event_consumption_precedes_the_el0_wait_trap() -> Result<(), Fault> {
    for event in [false, true] {
        let op = if event { 0xd503_20bf } else { 0xd503_201f };
        let code = [
            0xd2a8_0004,
            0xd518_c004,
            op,
            0x1000_0084,
            0xd518_4024,
            0xd518_401f,
            0xd69f_03e0,
            0xd503_205f,
            0xd400_0001,
        ];
        let mut machine = boot(&code)?;
        let handler = [
            0xd538_5202_u32,
            0xd538_4023,
            0xd283_0001,
            0xf2a8_0001,
            0xf900_0022,
            0xf900_0423,
        ];
        for (index, op) in handler.iter().enumerate() {
            machine.store(0x4000_0400 + index as u64 * 4, 4, u64::from(*op))?;
        }
        step(&mut machine, 9 + usize::from(event))?;
        step(&mut machine, handler.len())?;
        let syndrome = if event {
            (0x15 << 26) | (1 << 25)
        } else {
            (1 << 26) | (1 << 25) | (0x1e << 20) | 1
        };
        assert_eq!(machine.load(0x4000_1800, 8)?, syndrome);
        assert_eq!(
            machine.load(0x4000_1808, 8)?,
            if event { 0x4000_1064 } else { 0x4000_105c }
        );
    }
    Ok(())
}

#[test]
fn el0_interrupt_wait_traps_with_n_twi_clear_without_consuming_a_local_event() -> Result<(), Fault> {
    for event in [false, true] {
        let hint = if event { 0xd503_20bf } else { 0xd503_201f };
        let code = [
            0xd280_0004,
            0xd518_1004,
            0xd2a8_0004,
            0xd518_c004,
            hint,
            0x1000_0084,
            0xd518_4024,
            0xd518_401f,
            0xd69f_03e0,
            0xd503_207f,
            0xd400_0001,
        ];
        let mut machine = boot(&code)?;
        let handler = [
            0xd538_5202_u32,
            0xd538_4023,
            0xd283_0001,
            0xf2a8_0001,
            0xf900_0022,
            0xf900_0423,
            if event { 0xd503_205f } else { 0xd503_201f },
            0xd2a1_2000,
            0x5280_0821,
            0x3900_0001,
        ];
        for (index, op) in handler.iter().enumerate() {
            machine.store(0x4000_0400 + index as u64 * 4, 4, u64::from(*op))?;
        }
        step(&mut machine, 11 + handler.len())?;
        assert_eq!(machine.load(0x4000_1800, 8)?, (1 << 26) | (1 << 25) | (0x1e << 20));
        assert_eq!(machine.load(0x4000_1808, 8)?, 0x4000_1064);
        assert_eq!(machine.take_console(), b"A");
    }
    Ok(())
}

#[test]
fn el0_interrupt_wait_with_n_twi_set_waits_across_checkpoint_until_woken() -> Result<(), Fault> {
    let code = [
        0xd2a0_0024,
        0xd518_1004,
        0xd2a8_0004,
        0xd518_c004,
        0xd503_20bf,
        0x1000_0084,
        0xd518_4024,
        0xd518_401f,
        0xd69f_03e0,
        0xd503_207f,
        0xd400_0001,
    ];
    let mut machine = boot(&code)?;
    let handler = [0xd538_5202_u32, 0xd283_0001, 0xf2a8_0001, 0xf900_0022];
    for (index, op) in handler.iter().enumerate() {
        machine.store(0x4000_0400 + index as u64 * 4, 4, u64::from(*op))?;
    }
    step(&mut machine, 11)?;
    let checkpoint = machine.snapshot();
    for mut machine in [machine, Machine::restore(&checkpoint)?] {
        step(&mut machine, 20)?;
        assert_eq!(machine.load(0x4000_1800, 8)?, 0);
        machine.console_input(b"wake");
        step(&mut machine, 1 + handler.len())?;
        assert_eq!(machine.load(0x4000_1800, 8)?, (0x15 << 26) | (1 << 25));
    }
    Ok(())
}
