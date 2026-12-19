use std::arch::aarch64::uint8x16_t;
use std::arch::asm;

use super::*;

fn bytes(value: u128) -> uint8x16_t {
    unsafe { std::mem::transmute(value) }
}

fn bits(value: uint8x16_t) -> u128 {
    unsafe { std::mem::transmute(value) }
}

fn host_pair(op: u32, source: u128, prior: u128) -> u128 {
    let mut output = bytes(prior);
    let input = bytes(source);
    unsafe {
        match op {
            0x0f20_8461 => asm!(".inst 0x0f208461", inout("v1") output, in("v3") input, options(nostack)),
            0x4f20_8461 => asm!(".inst 0x4f208461", inout("v1") output, in("v3") input, options(nostack)),
            0x0f09_8461 => asm!(".inst 0x0f098461", inout("v1") output, in("v3") input, options(nostack)),
            0x0f08_8461 => asm!(".inst 0x0f088461", inout("v1") output, in("v3") input, options(nostack)),
            0x0f11_8461 => asm!(".inst 0x0f118461", inout("v1") output, in("v3") input, options(nostack)),
            0x0f10_8461 => asm!(".inst 0x0f108461", inout("v1") output, in("v3") input, options(nostack)),
            0x0f21_8461 => asm!(".inst 0x0f218461", inout("v1") output, in("v3") input, options(nostack)),
            0x4f09_8461 => asm!(".inst 0x4f098461", inout("v1") output, in("v3") input, options(nostack)),
            0x4f10_8461 => asm!(".inst 0x4f108461", inout("v1") output, in("v3") input, options(nostack)),
            _ => panic!("missing host oracle for {op:#010x}"),
        }
    }
    bits(output)
}

fn host_alias(op: u32, source: u128) -> u128 {
    let mut output = bytes(source);
    unsafe {
        match op {
            0x0f20_8400 => asm!(".inst 0x0f208400", inout("v0") output, options(nostack)),
            0x4f20_8400 => asm!(".inst 0x4f208400", inout("v0") output, options(nostack)),
            _ => panic!("missing host oracle for {op:#010x}"),
        }
    }
    bits(output)
}

#[test]
fn native_shrn_instructions_match_the_emulator() -> Result<(), Fault> {
    let source = 0xaabb_ccdd_eeff_0011_1122_3344_5566_7788_u128;
    let poison = u128::from_le_bytes([0xa5; 16]);
    assert_eq!(
        run_vectors(PROBE_SHRN, source, poison, 3, 1)?,
        host_pair(PROBE_SHRN, source, poison),
        "probe SHRN {PROBE_SHRN:#010x}"
    );
    for op in [
        0x4f20_8461,
        0x0f09_8461,
        0x0f08_8461,
        0x0f11_8461,
        0x0f10_8461,
        0x0f21_8461,
        0x4f09_8461,
        0x4f10_8461,
    ] {
        assert_eq!(
            run_vectors(op, source, poison, 3, 1)?,
            host_pair(op, source, poison),
            "opcode {op:#010x}"
        );
    }
    assert_eq!(
        run_vectors(0x0f20_8400, source, source, 0, 0)?,
        host_alias(0x0f20_8400, source)
    );
    assert_eq!(
        run_vectors(0x4f20_8400, source, source, 0, 0)?,
        host_alias(0x4f20_8400, source)
    );
    Ok(())
}
