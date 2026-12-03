use super::*;

#[test]
fn arm64_image_runs_uart_mmio_and_restores_registers() -> Result<(), Fault> {
    // MOVZ X0,#0x900,LSL #16; MOVZ W1,#65; STRB W1,[X0]; ADD W1,W1,#1; STRB W1,[X0].
    let bytes = image(&[0xd2a12000, 0x52800821, 0x39000001, 0x11000421, 0x39000001]);
    let mut m = Machine::boot(&bytes, 1)?;
    for _ in 0..4 {
        m.instruction()?;
    }
    assert_eq!(m.take_console(), b"A");
    let state = m.snapshot();
    for mut vm in [m, Machine::restore(&state)?] {
        vm.instruction()?;
        vm.instruction()?;
        assert_eq!(vm.take_console(), b"B");
    }
    Ok(())
}

#[test]
fn unknown_instruction_preserves_the_faulting_pc() -> Result<(), Fault> {
    let mut m = Machine::boot(&image(&[0xffff_ffff]), 1)?;
    m.instruction()?;
    for _ in 0..2 {
        assert!(matches!(
            m.instruction(),
            Err(Fault::Instruction {
                pc: 0x4000_1040,
                op: 0xffff_ffff
            })
        ));
    }
    Ok(())
}

#[test]
fn xpaclri_is_a_nop_when_pointer_authentication_is_not_advertised() -> Result<(), Fault> {
    let program = [
        0x5800_011e,
        0xd503_20ff,
        0x1000_0100,
        0xf900_001e,
        0xd538_0621,
        0xf900_0401,
        0xd538_0641,
        0xf900_0801,
    ];
    for link in [0_u64, u64::MAX, 0xabcd_fe00_1234_5678] {
        let mut bytes = image(&program);
        bytes.extend(link.to_le_bytes());
        bytes.extend([0xff; 24]);
        let mut machine = Machine::boot(&bytes, 1)?;
        machine.instruction()?;
        machine.instruction()?;
        let saved = machine.snapshot();
        for mut machine in [machine, Machine::restore(&saved)?] {
            for _ in 1..program.len() {
                machine.instruction()?;
            }
            assert_eq!(machine.load(0x4000_1068, 8)?, link);
            let isar1 = machine.load(0x4000_1070, 8)?;
            assert_eq!(isar1 & 0xff00_0ff0, 0, "PAuth is not implemented");
            assert_eq!(machine.load(0x4000_1078, 8)?, 0);
        }
    }
    Ok(())
}

#[test]
fn last_level_tlbi_variants_complete_on_the_uncached_walker() -> Result<(), Fault> {
    let mut machine = Machine::boot(&image(&[0xd50883a8, 0xd50887a8, 0xd50883e8, 0xd50887e8]), 1)?;
    for _ in 0..5 {
        machine.instruction()?;
    }
    Ok(())
}

#[test]
fn pl011_driver_reads_control_and_acknowledges_received_data() -> Result<(), Fault> {
    let program = [
        0xd2a12000, 0xb9403001, 0x39000001, 0x52800201, 0xb9003801, 0xb9404002, 0x39000002, 0x39400003, 0x39000003,
        0xb9404002, 0x39000002,
    ];
    let mut machine = Machine::boot(&image(&program), 1)?;
    machine.console_input(b"X");
    for _ in 0..4 {
        machine.instruction()?;
    }
    for mut machine in [Machine::restore(&machine.snapshot())?, machine] {
        for _ in 0..8 {
            machine.instruction()?;
        }
        assert_eq!(machine.take_console(), b"\x01\x10X\0");
    }
    Ok(())
}

#[test]
fn rcpc_loads_and_unscaled_stores_preserve_width_and_sign() -> Result<(), Fault> {
    let program = [
        0xd2a12000, 0xd10083e8, 0x529ff001, 0xb9000101, 0xb8bfc113, 0x39000013, 0x91002108, 0x591f8101, 0x599f8102,
        0xd378fc42, 0x39000002, 0x19df8102, 0xd360fc42, 0x39000002,
    ];
    let mut machine = Machine::boot(&image(&program), 1)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    assert_eq!(machine.take_console(), [0x80, 0xff, 0]);
    Ok(())
}

#[test]
fn rcpc_uses_the_stack_alignment_exception_before_a_data_access() -> Result<(), Fault> {
    // STLURB WZR,[SP]; LDAPURB WZR,[SP]; LDAPR WZR,[SP].
    for op in [0x190003ff, 0x194003ff, 0xb8bfc3ff, 0x68c10be1] {
        let mut program = vec![
            0xd2a1200a, 0xd2a80000, 0x91400400, 0xd518c000, // Set the UART and exception vector bases.
            0xd2800100, 0xd5181000, 0xd10047ff, op, // Enable EL1 stack alignment and misalign SP.
            0x528008c0, 0x39000140, 0x14000000, // Signal F if the instruction retires.
        ];
        program.resize((0x200 - 64) / 4, 0);
        program.extend([0xd5385200, 0xd35afc00, 0x39000140, 0x14000000]); // Emit ESR_EL1.EC.
        let mut machine = Machine::boot(&image(&program), 1)?;
        for _ in 0..16 {
            machine.instruction()?;
        }
        assert_eq!(machine.take_console(), [0x26], "instruction {op:08x}");
    }
    Ok(())
}

#[test]
fn el0_stack_access_uses_sa0_and_enters_the_lower_el_vector() -> Result<(), Fault> {
    let cases = [
        ("ldapr", 0xb8bfc3e1),
        ("ldapurb", 0x194003e1),
        ("stlurb", 0x190003e1),
        ("ldr", 0xb94003e1),
        ("str pre-index", 0xb8008fe1),
        ("ldp post-index", 0x28c10be1),
        ("ldpsw post-index", 0x68c10be1),
        ("ldrb register-offset", 0x387f6be1),
        ("ldxr", 0x885f7fe1),
        ("stlr", 0x889fffe1),
        ("cas", 0x88a17fe2),
        ("ldadd", 0xb82103e2),
        ("ld1 structure", 0x4c4073e0),
        ("ld1 lane", 0x0d4003e0),
        ("ldr via X9", 0xb9400121),
    ];
    for (name, op) in cases {
        for (control, check_user_sp) in [(0xd2800200, true), (0xd2800100, false)] {
            // Set SP_EL0 to an eight-byte-aligned address. ERET enters EL0t with X9 pointing to the same bytes.
            let mut program = vec![
                0xd2a1200a, 0xd2a80000, 0x91400400, 0xd518c000, 0xd10423e9, 0xd5184109, control, 0xd5181000,
                0xd2a00600, 0xd5181040, 0x10000080, 0xd5184020, 0xd518401f, 0xd69f03e0, op,
                0xd4000661, // SVC reaches the vector only if the memory access completed.
            ];
            program.resize((0x400 - 64) / 4, 0);
            program.extend([0xd5385200, 0xd35afc00, 0x39000140, 0xd5384000, 0x39000140, 0x14000000]);
            let mut machine = Machine::boot(&image(&program), 1)?;
            for _ in 0..24 {
                machine.instruction()?;
            }
            let expected_class = if check_user_sp && op != 0xb9400121 { 0x26 } else { 0x15 };
            assert_eq!(
                machine.take_console(),
                [expected_class, 0],
                "{name}, SA0={check_user_sp}"
            );
        }
    }
    Ok(())
}

#[test]
fn assembled_rcpc_register_and_immediate_variants_use_the_encoded_width() -> Result<(), Fault> {
    let base = 0x4010_0000 - 512;
    let register = 0xf182_93a4_b5c6_d7e8;
    let positive = 0x81fe_dabc_0123_4567;
    let original = 0xaabb_ccdd_eeff_1122;
    // SUB X5,SP,#512; LDR X3,[X5]; instruction; STR X3,[X5,#8].
    let run = |op| -> Result<(u64, u64), Fault> {
        let mut machine = Machine::boot(&image(&[0xd10803e5, 0xf94000a3, op, 0xf90004a3]), 1)?;
        machine.store(base, 8, register)?;
        machine.store(base - 256, 8, original)?;
        machine.store(base + 248, 8, positive)?;
        for _ in 0..5 {
            machine.instruction()?;
        }
        Ok((machine.load(base + 8, 8)?, machine.load(base - 256, 8)?))
    };
    for (op, expected) in [
        (0x38bfc0a3, 0xe8), // LDAPRB, LDAPRH, LDAPR W, LDAPR X.
        (0x78bfc0a3, 0xd7e8),
        (0xb8bfc0a3, 0xb5c6_d7e8),
        (0xf8bfc0a3, register),
        (0x194ff0a3, 0x81), // LDAPUR at positive byte offsets 255, 254, 252 and 248.
        (0x594fe0a3, 0x81fe),
        (0x994fc0a3, 0x81fe_dabc),
        (0xd94f80a3, positive),
        (0x198ff0a3, 0xffff_ffff_ffff_ff81), // LDAPURSB X/W, LDAPURSH X/W, LDAPURSW X.
        (0x19cff0a3, 0xffff_ff81),
        (0x598fe0a3, 0xffff_ffff_ffff_81fe),
        (0x59cfe0a3, 0xffff_81fe),
        (0x998fc0a3, 0xffff_ffff_81fe_dabc),
    ] {
        assert_eq!(run(op)?, (expected, original), "instruction {op:08x}");
    }
    for (op, expected) in [
        (0x191000a3, 0xaabb_ccdd_eeff_11e8), // STLURB, STLURH, STLUR W, STLUR X at -256.
        (0x591000a3, 0xaabb_ccdd_eeff_d7e8),
        (0x991000a3, 0xaabb_ccdd_b5c6_d7e8),
        (0xd91000a3, register),
    ] {
        assert_eq!(run(op)?, (register, expected), "instruction {op:08x}");
    }
    Ok(())
}

#[test]
fn paired_exclusives_keep_width_and_reservation_across_forks() -> Result<(), Fault> {
    let base = 0x4010_0000 - 512;
    for (bytes, load, store) in [
        (8, 0xc87f24a3, 0xc8270ca9), // LDXP/STXP using X registers.
        (8, 0xc87fa4a3, 0xc8278ca9), // LDAXP/STLXP using X registers.
        (4, 0x887f24a3, 0x88270ca9), // LDXP/STXP using W registers.
        (4, 0x887fa4a3, 0x88278ca9), // LDAXP/STLXP using W registers.
    ] {
        let first = if bytes == 8 { 0x0102_0304_0506_0708 } else { 0x8912_3456 };
        let second = if bytes == 8 { 0xfedc_ba98_7654_3210 } else { 0xfedc_ba98 };
        let program = [0xd10803e5, load, store, 0xf90010a7, 0xf90014a3, 0xf90018a9];
        let mut original = Machine::boot(&image(&program), 1)?;
        original.store(base, bytes, first)?;
        original.store(base + bytes as u64, bytes, second)?;
        for _ in 0..3 {
            original.instruction()?;
        }
        let mut changed = Machine::restore(&original.snapshot())?;
        changed.store(base + 24, 1, 1)?;
        let restored = Machine::restore(&original.snapshot())?;
        for (mut machine, expected_status) in [(original, 0), (restored, 0), (changed, 1)] {
            for _ in 0..4 {
                machine.instruction()?;
            }
            assert_eq!(machine.load(base + 32, 8)?, expected_status);
            assert_eq!(machine.load(base + 40, 8)?, first);
            assert_eq!(machine.load(base + 48, 8)?, second);
            let result = (machine.load(base, bytes)?, machine.load(base + bytes as u64, bytes)?);
            assert_eq!(
                result,
                if expected_status == 0 {
                    (second, first)
                } else {
                    (first, second)
                }
            );
        }
    }
    Ok(())
}
