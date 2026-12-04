use trogon_sandbox_arm64_core::{Fault, Machine};

fn state_after_hint(op: u32, user: bool) -> Result<Vec<u8>, Fault> {
    let mut code = vec![
        0xd295_79b0_u32,
        0xd28e_ca91,
        0xd290_001e,
        0xd2b4_0004,
        0xd51b_4204,
        0xd503_20bf,
    ];
    if user {
        code.extend([0x1000_0084, 0xd518_4024, 0xd518_401f, 0xd69f_03e0]);
    }
    let target = 0x4000_1040 + code.len() as u64 * 4;
    code.push(op);
    let mut bytes = vec![0_u8; 64];
    bytes[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    bytes[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    bytes[56..60].copy_from_slice(b"ARM\x64");
    for instruction in &code {
        bytes.extend(instruction.to_le_bytes());
    }
    let mut machine = Machine::boot(&bytes, 1)?;
    for _ in 0..=code.len() {
        machine.instruction()?;
    }
    machine.store(target, 4, 0xd503_201f)?;
    Ok(machine.snapshot())
}

#[test]
fn csdb_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    assert_eq!(
        state_after_hint(0xd503_229f, false)?,
        state_after_hint(0xd503_201f, false)?
    );
    Ok(())
}

#[test]
fn yield_has_no_scheduling_state_on_the_single_pe_machine() -> Result<(), Fault> {
    for user in [false, true] {
        assert_eq!(
            state_after_hint(0xd503_203f, user)?,
            state_after_hint(0xd503_201f, user)?
        );
    }
    Ok(())
}

#[test]
fn unallocated_and_absent_feature_hints_preserve_state_at_el0_and_el1() -> Result<(), Fault> {
    for user in [false, true] {
        let expected = state_after_hint(0xd503_201f, user)?;
        for immediate in 0..128 {
            if (2..=5).contains(&immediate) {
                continue;
            }
            let op = 0xd503_201f | (immediate << 5);
            assert_eq!(state_after_hint(op, user)?, expected, "opcode {op:#010x}, user {user}");
        }
    }
    for op in [0xd503_200f, 0xd503_001f, 0xd513_201f, 0xdac1_43fe] {
        assert!(matches!(state_after_hint(op, false), Err(Fault::Instruction { op: fault, .. }) if fault == op));
    }
    Ok(())
}
