use super::*;

#[test]
fn valid_multi_register_single_structure_encodings_execute() -> Result<(), Fault> {
    let mut failures = Vec::new();
    for (op, count, load, replicate) in [
        (0x0d60_0040, 2, true, false),
        (0x0d20_0040, 2, false, false),
        (0x0d40_2040, 3, true, false),
        (0x0d00_2040, 3, false, false),
        (0x0d60_2040, 4, true, false),
        (0x0d20_2040, 4, false, false),
        (0x0d60_c040, 2, true, true),
        (0x0d40_e040, 3, true, true),
        (0x0d60_e040, 4, true, true),
    ] {
        let mut fixture = prepared(op, DATA, 0, 0, true)?;
        step(&mut fixture.machine, fixture.setup)?;
        let mut expected = std::array::from_fn(initial);
        if let Err(fault) = fixture.machine.instruction() {
            failures.push((op, fault));
            fixture.machine.store(fixture.target, 4, 0xd503_201f)?;
            fixture.machine.instruction()?;
        } else if load {
            for (slot, vector) in expected[..count].iter_mut().enumerate() {
                if replicate {
                    vector[..8].fill(input(slot));
                    vector[8..].fill(0);
                } else {
                    vector[0] = input(slot);
                }
            }
        }
        step(&mut fixture.machine, fixture.capture)?;
        assert_eq!(captured_vectors(&mut fixture.machine)?, expected, "opcode {op:#010x}");
        assert_eq!(fixture.machine.load(CAPTURE + 64, 8)?, DATA);
    }
    assert!(
        failures.is_empty(),
        "valid single-structure instruction failures: {failures:?}"
    );
    Ok(())
}

fn success(encoding: Encoding, base: u64, control: u64) -> Result<(), Fault> {
    let op = encoding.word();
    let mut fixture = prepared(op, base, 0x28, control, true)?;
    step(&mut fixture.machine, fixture.setup + 1 + fixture.capture)?;
    assert_eq!(
        captured_vectors(&mut fixture.machine)?,
        encoding.expected_vectors(encoding.registers),
        "opcode {op:#010x}"
    );
    assert_eq!(
        fixture.machine.load(CAPTURE + 64, 8)?,
        encoding.base_after(base),
        "opcode {op:#010x}"
    );
    assert_eq!(fixture.machine.load(CAPTURE + 72, 8)?, 0, "opcode {op:#010x}");
    for (offset, expected) in [(96, 0x0400_0000), (104, 0x0800_009f), (112, 0xa000_0000)] {
        assert_eq!(fixture.machine.load(CAPTURE + offset, 8)?, expected);
    }
    for index in 0..(encoding.registers * encoding.bytes + 4) as usize {
        let expected = match encoding.transfer {
            Transfer::StoreLane(lane) if index < (encoding.registers * encoding.bytes) as usize => {
                initial(index / encoding.bytes as usize)
                    [lane as usize * encoding.bytes as usize + index % encoding.bytes as usize]
            }
            _ => input(index),
        };
        assert_eq!(
            fixture.machine.load(base + index as u64, 1)?,
            u64::from(expected),
            "opcode {op:#010x}, byte {index}"
        );
    }
    Ok(())
}

#[test]
fn lane_transfers_cover_widths_every_lane_wrap_and_post_index() -> Result<(), Fault> {
    for registers in 1..=4 {
        for bytes in [1, 2, 4, 8] {
            for lane in 0..16 / bytes {
                for transfer in [Transfer::LoadLane(lane), Transfer::StoreLane(lane)] {
                    for writeback in [Writeback::None, Writeback::Immediate, Writeback::Register] {
                        for first in [0, 30, 31] {
                            success(
                                Encoding {
                                    registers,
                                    bytes,
                                    first,
                                    rn: 2,
                                    transfer,
                                    writeback,
                                },
                                DATA,
                                0,
                            )?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn replicate_transfers_cover_both_vector_widths_and_clear_only_successful_destinations() -> Result<(), Fault> {
    for registers in 1..=4 {
        for bytes in [1, 2, 4, 8] {
            for wide in [false, true] {
                for writeback in [Writeback::None, Writeback::Immediate, Writeback::Register] {
                    for first in [0, 30, 31] {
                        success(
                            Encoding {
                                registers,
                                bytes,
                                first,
                                rn: 2,
                                transfer: Transfer::Replicate(wide),
                                writeback,
                            },
                            DATA,
                            0,
                        )?;
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn stack_bases_and_post_index_aliases_use_the_original_general_register_value() -> Result<(), Fault> {
    for registers in 2..=4 {
        for bytes in [1, 2, 4, 8] {
            for transfer in [
                Transfer::LoadLane(0),
                Transfer::StoreLane(16 / bytes - 1),
                Transfer::Replicate(false),
            ] {
                for writeback in [Writeback::None, Writeback::Immediate, Writeback::Register] {
                    success(
                        Encoding {
                            registers,
                            bytes,
                            first: 31,
                            rn: 31,
                            transfer,
                            writeback,
                        },
                        DATA,
                        1 << 3,
                    )?;
                }
                success(
                    Encoding {
                        registers,
                        bytes,
                        first: 2,
                        rn: 2,
                        transfer,
                        writeback: Writeback::Alias,
                    },
                    DATA,
                    0,
                )?;
            }
        }
    }
    Ok(())
}

#[test]
fn element_faults_commit_only_the_completed_register_prefix_without_writeback() -> Result<(), Fault> {
    for registers in 2..=4 {
        for bytes in [4, 8] {
            for transfer in [
                Transfer::LoadLane(0),
                Transfer::LoadLane(16 / bytes - 1),
                Transfer::StoreLane(1),
                Transfer::Replicate(false),
                Transfer::Replicate(true),
            ] {
                for completed in 0..registers {
                    let base = RAM_END - u64::from(completed * bytes);
                    for writeback in [Writeback::Immediate, Writeback::Register, Writeback::Alias] {
                        let encoding = Encoding {
                            registers,
                            bytes,
                            first: 31,
                            rn: 2,
                            transfer,
                            writeback,
                        };
                        let mut fixture = prepared(encoding.word(), base, 0x28, 0, true)?;
                        step(&mut fixture.machine, fixture.setup)?;
                        assert!(
                            matches!(fixture.machine.instruction(), Err(Fault::Address(RAM_END))),
                            "opcode {:#010x}, completed {completed}",
                            encoding.word()
                        );
                        fixture.machine.store(fixture.target, 4, 0xd503_201f)?;
                        step(&mut fixture.machine, 1 + fixture.capture)?;
                        assert_eq!(
                            captured_vectors(&mut fixture.machine)?,
                            encoding.expected_vectors(completed)
                        );
                        assert_eq!(fixture.machine.load(CAPTURE + 64, 8)?, base);
                        if let Transfer::StoreLane(lane) = transfer {
                            for index in 0..(completed * bytes) as usize {
                                assert_eq!(
                                    fixture.machine.load(base + index as u64, 1)?,
                                    u64::from(
                                        initial(index / bytes as usize)
                                            [lane as usize * bytes as usize + index % bytes as usize]
                                    )
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn translation_aborts_preserve_the_completed_prefix_fault_address_and_original_base() -> Result<(), Fault> {
    for registers in 2..=4 {
        for bytes in [1, 2, 4, 8] {
            for transfer in [
                Transfer::LoadLane(0),
                Transfer::LoadLane(16 / bytes - 1),
                Transfer::StoreLane(0),
                Transfer::StoreLane(16 / bytes - 1),
                Transfer::Replicate(false),
                Transfer::Replicate(true),
            ] {
                for completed in 0..registers {
                    let base = DATA + 4096 - u64::from(completed * bytes);
                    for writeback in [Writeback::Immediate, Writeback::Register] {
                        let encoding = Encoding {
                            registers,
                            bytes,
                            first: 31,
                            rn: 2,
                            transfer,
                            writeback,
                        };
                        let mut fixture = prepared(encoding.word(), base, 0x28, 0, true)?;
                        missing_page(&mut fixture.machine, DATA + 4096)?;
                        step(&mut fixture.machine, fixture.setup + 1 + fixture.capture)?;
                        assert_eq!(
                            captured_vectors(&mut fixture.machine)?,
                            encoding.expected_vectors(completed)
                        );
                        assert_eq!(fixture.machine.load(CAPTURE + 64, 8)?, base);
                        let syndrome = fixture.machine.load(CAPTURE + 72, 8)?;
                        assert_eq!(syndrome >> 26, 0x25);
                        assert_eq!(syndrome & 63, 7);
                        assert_eq!(
                            (syndrome >> 6) & 1,
                            u64::from(matches!(transfer, Transfer::StoreLane(_)))
                        );
                        assert_eq!(fixture.machine.load(CAPTURE + 80, 8)?, DATA + 4096);
                        assert_eq!(fixture.machine.load(CAPTURE + 88, 8)?, fixture.target);
                        if let Transfer::StoreLane(lane) = transfer {
                            for index in 0..(completed * bytes) as usize {
                                assert_eq!(
                                    fixture.machine.load(base + index as u64, 1)?,
                                    u64::from(
                                        initial(index / bytes as usize)
                                            [lane as usize * bytes as usize + index % bytes as usize]
                                    )
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn fp_access_traps_precede_stack_or_data_alignment_without_register_or_memory_effects() -> Result<(), Fault> {
    for registers in 2..=4 {
        for bytes in [1, 2, 4, 8] {
            for transfer in [
                Transfer::LoadLane(0),
                Transfer::StoreLane(0),
                Transfer::Replicate(false),
                Transfer::Replicate(true),
            ] {
                for rn in [2, 31] {
                    let encoding = Encoding {
                        registers,
                        bytes,
                        first: 31,
                        rn,
                        transfer,
                        writeback: Writeback::Immediate,
                    };
                    let mut fixture = prepared(encoding.word(), DATA + 1, 0, 2 | (1 << 3), false)?;
                    step(&mut fixture.machine, fixture.setup + 1 + fixture.capture)?;
                    assert_eq!(captured_vectors(&mut fixture.machine)?, std::array::from_fn(initial));
                    assert_eq!(fixture.machine.load(CAPTURE + 64, 8)?, DATA + 1);
                    assert_eq!(fixture.machine.load(CAPTURE + 72, 8)?, (7 << 26) | (1 << 25));
                    assert_eq!(fixture.machine.load(CAPTURE + 88, 8)?, fixture.target);
                    for offset in 0..32 {
                        assert_eq!(
                            fixture.machine.load(DATA + 1 + offset, 1)?,
                            u64::from(input(offset as usize))
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn stack_and_data_alignment_abort_before_the_first_element() -> Result<(), Fault> {
    for registers in 2..=4 {
        for bytes in [1, 2, 4, 8] {
            for transfer in [
                Transfer::LoadLane(0),
                Transfer::StoreLane(0),
                Transfer::Replicate(false),
                Transfer::Replicate(true),
            ] {
                for rn in [2, 31] {
                    let encoding = Encoding {
                        registers,
                        bytes,
                        first: 31,
                        rn,
                        transfer,
                        writeback: Writeback::Immediate,
                    };
                    if rn == 2 && bytes == 1 {
                        success(encoding, DATA + 1, 2 | (1 << 3))?;
                        continue;
                    }
                    let mut fixture = prepared(encoding.word(), DATA + 1, 0, 2 | (1 << 3), true)?;
                    step(&mut fixture.machine, fixture.setup + 1 + fixture.capture)?;
                    assert_eq!(captured_vectors(&mut fixture.machine)?, std::array::from_fn(initial));
                    assert_eq!(fixture.machine.load(CAPTURE + 64, 8)?, DATA + 1);
                    let syndrome = fixture.machine.load(CAPTURE + 72, 8)?;
                    assert_eq!(syndrome >> 26, if rn == 31 { 0x26 } else { 0x25 });
                    if rn == 2 {
                        assert_eq!(syndrome & 63, 0x21);
                        assert_eq!(
                            (syndrome >> 6) & 1,
                            u64::from(matches!(transfer, Transfer::StoreLane(_)))
                        );
                        assert_eq!(fixture.machine.load(CAPTURE + 80, 8)?, DATA + 1);
                    }
                    assert_eq!(fixture.machine.load(CAPTURE + 88, 8)?, fixture.target);
                    for offset in 0..32 {
                        assert_eq!(
                            fixture.machine.load(DATA + 1 + offset, 1)?,
                            u64::from(input(offset as usize))
                        );
                    }
                }
                success(
                    Encoding {
                        registers,
                        bytes,
                        first: 31,
                        rn: 2,
                        transfer,
                        writeback: Writeback::Immediate,
                    },
                    DATA + 1,
                    0,
                )?;
            }
        }
    }
    Ok(())
}

#[test]
fn reserved_structure_encodings_fail_before_fp_or_stack_checks() -> Result<(), Fault> {
    for registers in 1..=4 {
        let base = Encoding {
            registers,
            bytes: 1,
            first: 31,
            rn: 31,
            transfer: Transfer::LoadLane(0),
            writeback: Writeback::None,
        }
        .word();
        for op in [
            base | (1 << 16),
            base | (1 << 14) | (1 << 10),
            base | (1 << 14) | (3 << 10),
            base | (2 << 14) | (2 << 10),
            base | (2 << 14) | (3 << 10),
            base | (2 << 14) | (1 << 10) | (1 << 12),
            (base & !(1 << 22)) | (3 << 14),
            base | (3 << 14) | (1 << 12),
        ] {
            let mut fixture = prepared(op, DATA + 1, 0, 2 | (1 << 3), false)?;
            step(&mut fixture.machine, fixture.setup)?;
            assert!(
                matches!(fixture.machine.instruction(), Err(Fault::Instruction { op: actual, .. }) if actual == op)
            );
            fixture.machine.store(fixture.target, 4, 0xd503_201f)?;
            step(&mut fixture.machine, 1 + fixture.capture)?;
            assert_eq!(captured_vectors(&mut fixture.machine)?, std::array::from_fn(initial));
            assert_eq!(fixture.machine.load(CAPTURE + 64, 8)?, DATA + 1);
        }
    }
    Ok(())
}

#[test]
fn fp_access_covers_every_fpen_value_at_both_execution_levels() -> Result<(), Fault> {
    for registers in 2..=4 {
        for transfer in [
            Transfer::LoadLane(0),
            Transfer::StoreLane(0),
            Transfer::Replicate(false),
            Transfer::Replicate(true),
        ] {
            let encoding = Encoding {
                registers,
                bytes: 4,
                first: 31,
                rn: 2,
                transfer,
                writeback: Writeback::Immediate,
            };
            for user in [false, true] {
                for fpen in 0..4 {
                    let permitted = fpen == 3 || (!user && fpen == 1);
                    let mut fixture = prepared_access(encoding.word(), DATA, 0, 0, fpen, user)?;
                    step(&mut fixture.machine, fixture.setup)?;
                    fixture.machine.instruction()?;
                    if permitted && user {
                        fixture.machine.instruction()?;
                    }
                    step(&mut fixture.machine, fixture.capture)?;
                    assert_eq!(
                        captured_vectors(&mut fixture.machine)?,
                        encoding.expected_vectors(if permitted { registers } else { 0 }),
                        "user={user} FPEN={fpen}"
                    );
                    assert_eq!(
                        fixture.machine.load(CAPTURE + 64, 8)?,
                        if permitted { encoding.base_after(DATA) } else { DATA }
                    );
                    if !permitted {
                        assert_eq!(fixture.machine.load(CAPTURE + 72, 8)?, (7 << 26) | (1 << 25));
                        assert_eq!(fixture.machine.load(CAPTURE + 88, 8)?, fixture.target);
                    } else if user {
                        assert_eq!(fixture.machine.load(CAPTURE + 72, 8)?, (0x15 << 26) | (1 << 25));
                        assert_eq!(fixture.machine.load(CAPTURE + 88, 8)?, fixture.target + 8);
                    } else {
                        assert_eq!(fixture.machine.load(CAPTURE + 72, 8)?, 0);
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn el0_stack_alignment_and_data_abort_checks_preserve_user_sp_and_vectors() -> Result<(), Fault> {
    for registers in 2..=4 {
        for transfer in [
            Transfer::LoadLane(0),
            Transfer::StoreLane(0),
            Transfer::Replicate(false),
            Transfer::Replicate(true),
        ] {
            for rn in [2, 31] {
                let encoding = Encoding {
                    registers,
                    bytes: 8,
                    first: 31,
                    rn,
                    transfer,
                    writeback: Writeback::Immediate,
                };
                let mut fixture = prepared_access(encoding.word(), DATA + 1, 0, 2 | (1 << 4), 3, true)?;
                step(&mut fixture.machine, fixture.setup + 1 + fixture.capture)?;
                assert_eq!(captured_vectors(&mut fixture.machine)?, std::array::from_fn(initial));
                assert_eq!(fixture.machine.load(CAPTURE + 64, 8)?, DATA + 1);
                let syndrome = fixture.machine.load(CAPTURE + 72, 8)?;
                assert_eq!(syndrome >> 26, if rn == 31 { 0x26 } else { 0x24 });
                if rn == 2 {
                    assert_eq!(syndrome & 63, 0x21);
                    assert_eq!(fixture.machine.load(CAPTURE + 80, 8)?, DATA + 1);
                }
                assert_eq!(fixture.machine.load(CAPTURE + 88, 8)?, fixture.target);
            }
        }
    }
    Ok(())
}
