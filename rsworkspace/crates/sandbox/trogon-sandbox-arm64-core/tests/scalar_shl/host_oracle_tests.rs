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
            0x5f40_5420 => asm!(".inst 0x5f405420", inout("v0") output, in("v1") input, options(nostack)),
            0x5f78_5420 => asm!(".inst 0x5f785420", inout("v0") output, in("v1") input, options(nostack)),
            0x5f7f_5420 => asm!(".inst 0x5f7f5420", inout("v0") output, in("v1") input, options(nostack)),
            0x5f40_57df => asm!(".inst 0x5f4057df", inout("v31") output, in("v30") input, options(nostack)),
            0x5f78_57df => asm!(".inst 0x5f7857df", inout("v31") output, in("v30") input, options(nostack)),
            0x5f7f_57df => asm!(".inst 0x5f7f57df", inout("v31") output, in("v30") input, options(nostack)),
            0x4f40_5420 => asm!(".inst 0x4f405420", inout("v0") output, in("v1") input, options(nostack)),
            0x4f78_5420 => asm!(".inst 0x4f785420", inout("v0") output, in("v1") input, options(nostack)),
            0x4f7f_5420 => asm!(".inst 0x4f7f5420", inout("v0") output, in("v1") input, options(nostack)),
            0x0f0f_5420 => asm!(".inst 0x0f0f5420", inout("v0") output, in("v1") input, options(nostack)),
            0x4f0f_5420 => asm!(".inst 0x4f0f5420", inout("v0") output, in("v1") input, options(nostack)),
            0x0f1f_5420 => asm!(".inst 0x0f1f5420", inout("v0") output, in("v1") input, options(nostack)),
            0x4f3f_5420 => asm!(".inst 0x4f3f5420", inout("v0") output, in("v1") input, options(nostack)),
            _ => panic!("missing host oracle for {op:#010x}"),
        }
    }
    bits(output)
}

fn host_alias(op: u32, source: u128) -> u128 {
    let mut output = bytes(source);
    unsafe {
        match op {
            0x5f40_5508 => asm!(".inst 0x5f405508", inout("v8") output, options(nostack)),
            0x5f78_5508 => asm!(".inst 0x5f785508", inout("v8") output, options(nostack)),
            0x5f7f_5508 => asm!(".inst 0x5f7f5508", inout("v8") output, options(nostack)),
            0x4f78_5508 => asm!(".inst 0x4f785508", inout("v8") output, options(nostack)),
            _ => panic!("missing host oracle for {op:#010x}"),
        }
    }
    bits(output)
}

#[test]
fn native_scalar_shl_instructions_match_the_emulator() -> Result<(), Fault> {
    let source = PROBE_SOURCE;
    let poison = u128::from_le_bytes([0xa5; 16]);
    assert_eq!(host_alias(PROBE_SHL, source), PROBE_RESULT);
    assert_eq!(
        run_vectors(PROBE_SHL, source, source, 8, 8)?,
        host_alias(PROBE_SHL, source),
        "probe scalar SHL {PROBE_SHL:#010x}"
    );
    for (op, src, dst) in [
        (0x5f40_5420, 1, 0),
        (0x5f78_5420, 1, 0),
        (0x5f7f_5420, 1, 0),
        (0x5f40_57df, 30, 31),
        (0x5f78_57df, 30, 31),
        (0x5f7f_57df, 30, 31),
        (0x4f40_5420, 1, 0),
        (0x4f78_5420, 1, 0),
        (0x4f7f_5420, 1, 0),
        (0x0f0f_5420, 1, 0),
        (0x4f0f_5420, 1, 0),
        (0x0f1f_5420, 1, 0),
        (0x4f3f_5420, 1, 0),
    ] {
        assert_eq!(
            run_vectors(op, source, poison, src, dst)?,
            host_pair(op, source, poison),
            "opcode {op:#010x}"
        );
    }
    for op in [0x5f40_5508, 0x5f78_5508, 0x5f7f_5508, 0x4f78_5508] {
        assert_eq!(
            run_vectors(op, source, source, 8, 8)?,
            host_alias(op, source),
            "alias opcode {op:#010x}"
        );
    }
    Ok(())
}
