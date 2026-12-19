use std::arch::aarch64::uint8x16_t;
use std::arch::asm;

use super::*;

fn bytes(value: u128) -> uint8x16_t {
    unsafe { std::mem::transmute(value) }
}

fn bits(value: uint8x16_t) -> u128 {
    unsafe { std::mem::transmute(value) }
}

fn host_pair(op: u32, left: u128, right: u128) -> u128 {
    let mut output = bytes(0);
    unsafe {
        if op == 0x0e22_e020 {
            asm!(".inst 0x0e22e020", out("v0") output, in("v1") bytes(left), in("v2") bytes(right), options(nostack));
        } else if op == 0x4e22_e020 {
            asm!(".inst 0x4e22e020", out("v0") output, in("v1") bytes(left), in("v2") bytes(right), options(nostack));
        } else if op == 0x0ee2_e020 {
            asm!(".inst 0x0ee2e020", out("v0") output, in("v1") bytes(left), in("v2") bytes(right), options(nostack));
        } else if op == 0x4ee2_e020 {
            asm!(".inst 0x4ee2e020", out("v0") output, in("v1") bytes(left), in("v2") bytes(right), options(nostack));
        } else {
            asm!(".inst 0x4ef4e280", out("v0") output, in("v20") bytes(left), options(nostack));
        }
    }
    bits(output)
}

fn host_alias(op: u32, source: u128) -> u128 {
    let mut output = bytes(source);
    unsafe {
        if op == 0x0e20_e000 {
            asm!(".inst 0x0e20e000", inout("v0") output, options(nostack));
        } else if op == 0x4e20_e000 {
            asm!(".inst 0x4e20e000", inout("v0") output, options(nostack));
        } else if op == 0x0ee0_e000 {
            asm!(".inst 0x0ee0e000", inout("v0") output, options(nostack));
        } else {
            asm!(".inst 0x4ee0e000", inout("v0") output, options(nostack));
        }
    }
    bits(output)
}

#[test]
fn native_pmull_instructions_match_the_emulator() -> Result<(), Fault> {
    let source = u128::from(0xff_u64) | (u128::from(0x8000_0000_0000_0003_u64) << 64);
    assert_eq!(
        host_pair(PROBE_PMULL2, source, source),
        u128::from(5_u64) | (u128::from(1_u64 << 62) << 64)
    );
    assert_eq!(
        run_vectors(PROBE_PMULL2, &[(0, u128::MAX), (20, source)], 0)?,
        host_pair(PROBE_PMULL2, source, source),
        "probe PMULL2 {PROBE_PMULL2:#010x}"
    );

    let mut random = 0x51f0_aa55;
    for _ in 0..8 {
        let left = random_vector(&mut random);
        let right = random_vector(&mut random);
        for op in [
            pmull(0, 0, 0, 1, 2),
            pmull(1, 0, 0, 1, 2),
            pmull(0, 3, 0, 1, 2),
            pmull(1, 3, 0, 1, 2),
        ] {
            assert_eq!(
                run_vectors(op, &[(0, 0), (1, left), (2, right)], 0)?,
                host_pair(op, left, right),
                "opcode {op:#010x}"
            );
        }
        for op in [
            pmull(0, 0, 0, 0, 0),
            pmull(1, 0, 0, 0, 0),
            pmull(0, 3, 0, 0, 0),
            pmull(1, 3, 0, 0, 0),
        ] {
            assert_eq!(
                run_vectors(op, &[(0, left)], 0)?,
                host_alias(op, left),
                "alias opcode {op:#010x}"
            );
        }
    }
    Ok(())
}
