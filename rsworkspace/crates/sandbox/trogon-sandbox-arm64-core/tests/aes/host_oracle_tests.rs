use std::arch::aarch64::uint8x16_t;
use std::arch::asm;

use super::*;

fn bytes(value: u128) -> uint8x16_t {
    unsafe { std::mem::transmute(value) }
}

fn bits(value: uint8x16_t) -> u128 {
    unsafe { std::mem::transmute(value) }
}

fn host_aese(state: u128, key: u128) -> u128 {
    let mut output = bytes(state);
    unsafe {
        asm!("aese v0.16b, v1.16b", inout("v0") output, in("v1") bytes(key), options(nostack));
    }
    bits(output)
}

fn host_aesd(state: u128, key: u128) -> u128 {
    let mut output = bytes(state);
    unsafe {
        asm!("aesd v0.16b, v1.16b", inout("v0") output, in("v1") bytes(key), options(nostack));
    }
    bits(output)
}

fn host_aesmc(source: u128) -> u128 {
    let mut output = bytes(0);
    unsafe {
        asm!("aesmc v0.16b, v1.16b", out("v0") output, in("v1") bytes(source), options(nostack));
    }
    bits(output)
}

fn host_aesimc(source: u128) -> u128 {
    let mut output = bytes(0);
    unsafe {
        asm!("aesimc v0.16b, v1.16b", out("v0") output, in("v1") bytes(source), options(nostack));
    }
    bits(output)
}

fn host_probe_aese() -> u128 {
    let mut output = bytes(0);
    unsafe {
        asm!("aese v0.16b, v0.16b", inout("v0") output, options(nostack));
    }
    bits(output)
}

#[test]
fn native_aes_instructions_match_the_emulator() -> Result<(), Fault> {
    assert_eq!(host_probe_aese(), u128::from_le_bytes([0x63; 16]));
    assert_eq!(
        run_vectors(PROBE_AESE, &[(1, 0)], 1)?,
        host_probe_aese(),
        "probe AESE {PROBE_AESE:#010x}"
    );

    let mut random = 0x1234_5678;
    for _ in 0..8 {
        let state = random_vector(&mut random);
        let key = random_vector(&mut random);
        assert_eq!(aese(state, key), host_aese(state, key));
        assert_eq!(
            run_vectors(aes2(AESE, 4, 5), &[(4, state), (5, key)], 4)?,
            host_aese(state, key)
        );
        assert_eq!(
            run_vectors(aes2(AESE, 4, 4), &[(4, state)], 4)?,
            host_aese(state, state)
        );

        assert_eq!(aesd(state, key), host_aesd(state, key));
        assert_eq!(
            run_vectors(aes2(AESD, 4, 5), &[(4, state), (5, key)], 4)?,
            host_aesd(state, key)
        );

        assert_eq!(aesmc(state), host_aesmc(state));
        assert_eq!(
            run_vectors(aes2(AESMC, 4, 5), &[(4, 0), (5, state)], 4)?,
            host_aesmc(state)
        );
        assert_eq!(run_vectors(aes2(AESMC, 4, 4), &[(4, state)], 4)?, host_aesmc(state));

        assert_eq!(aesimc(state), host_aesimc(state));
        assert_eq!(
            run_vectors(aes2(AESIMC, 4, 5), &[(4, 0), (5, state)], 4)?,
            host_aesimc(state)
        );
    }
    Ok(())
}
