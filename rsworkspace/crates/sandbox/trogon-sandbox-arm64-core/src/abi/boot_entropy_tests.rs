#![allow(clippy::expect_used, reason = "a broken buffer fixture must fail the test")]

use super::*;

fn kernel() -> Vec<u8> {
    let mut kernel = vec![0_u8; 64];
    kernel[16..24].copy_from_slice(&64_u64.to_le_bytes());
    kernel[56..60].copy_from_slice(b"ARM\x64");
    kernel
}

fn put(bytes: &[u8]) -> (u32, u32) {
    let len = u32::try_from(bytes.len()).expect("buffer length");
    let pointer = wasm_alloc(len);
    if !bytes.is_empty() {
        STATE.with_borrow_mut(|state| {
            state
                .buffers
                .get_mut(&pointer)
                .expect("allocated buffer")
                .copy_from_slice(bytes);
        });
    }
    (pointer, len)
}

fn configure_disk() {
    let (pointer, length) = put(&[0]);
    assert_eq!(vm_configure_disk(8192, 4096, 0, pointer, length), 0);
}

fn cold_boot(seed: &[u8]) -> i32 {
    vm_destroy();
    configure_disk();
    let kernel = kernel();
    let initrd = [0_u8; 1];
    let (kp, kn) = put(&kernel);
    let (ip, il) = put(&initrd);
    let (ap, al) = put(b"");
    let (sp, sl) = put(seed);
    vm_cold_boot(1, 0.0, kp, kn, ip, il, 0, ap, al, sp, sl)
}

fn last_error() -> String {
    STATE.with_borrow(|state| state.error.clone())
}

#[test]
fn thirty_two_byte_image_boot_still_succeeds() {
    assert_eq!(cold_boot(&[0xA5; 32]), 0, "{}", last_error());
    vm_destroy();
}

#[test]
fn darwin_image_boot_accepts_the_additive_seed_buffer() {
    let mut seed = [0x11_u8; 288];
    seed[32..].fill(0x22);
    assert_eq!(cold_boot(&seed), 0, "{}", last_error());
    vm_destroy();
}

#[test]
fn malformed_seed_buffers_fail_closed_without_leaking_seed_bytes() {
    for seed in [
        Vec::new(),
        vec![0x11; 31],
        vec![0x11; 33],
        vec![0x11; 256],
        vec![0x11; 287],
        vec![0x11; 289],
        {
            let mut seed = vec![0x11; 288];
            seed[32..].fill(0);
            seed
        },
    ] {
        assert_eq!(cold_boot(&seed), -1);
        let error = last_error();
        assert!(error.contains("Image"), "{error}");
        assert!(!error.bytes().any(|byte| byte == 0x11 || byte == 0x22));
    }
    vm_destroy();
}
