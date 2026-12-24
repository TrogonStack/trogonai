#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::{
    process::Command,
    time::{Duration, Instant},
};
use trogon_sandbox_conformance::CommandProfile;

use crate::signed_worker::wasm_conformance::{UTILS_ENV, load};

#[test]
fn native_darwin_conformance_keeps_posix_utility_argv() {
    assert!(load("native", None).expect("native profile").is_none());
    assert_eq!(CommandProfile::posix().echo("hello"), ["echo", "hello"]);
}

#[test]
fn wasm_darwin_conformance_requires_the_staged_utility() {
    let error = load("wasm", None).expect_err("missing utility");
    assert!(
        error.to_string().contains(UTILS_ENV),
        "missing utility was not refused: {error}"
    );
}

#[test]
fn wasm_darwin_conformance_refuses_a_non_macho_fixture() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("not-macho");
    std::fs::write(&path, b"#!/bin/sh\n").expect("write");
    let error = load("wasm", Some(path.as_os_str())).expect_err("script fixture");
    assert!(
        error.to_string().contains("Mach-O"),
        "non-Mach-O fixture was accepted: {error}"
    );
}

#[test]
fn wasm_darwin_conformance_refuses_macho_dylibs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("dylib");
    let mut header = [0_u8; 32];
    header[0..4].copy_from_slice(&0xfeed_facf_u32.to_le_bytes());
    header[4..8].copy_from_slice(&0x0100_000c_u32.to_le_bytes());
    header[12..16].copy_from_slice(&6_u32.to_le_bytes());
    std::fs::write(&path, header).expect("write header");
    let error = load("wasm", Some(path.as_os_str())).expect_err("dynamic library fixture");
    assert!(error.to_string().contains("Mach-O executable"));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn wasm_darwin_conformance_loads_exact_utility_bytes() {
    let compiled = compile_utils();
    let bytes = load("wasm", Some(compiled.path().as_os_str()))
        .expect("wasm profile")
        .expect("wasm staging");
    assert_eq!(bytes, std::fs::read(compiled.path()).expect("compiled utility"));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn uploaded_utils_copy_exact_bytes_and_wait_with_nanosleep() {
    let compiled = compile_utils();
    let binary = b"line one\0\n\xff\xfe binary tail";
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("payload.bin");
    std::fs::write(&file, binary).expect("write payload");

    let echo = Command::new(compiled.path())
        .args(["echo", "hello"])
        .output()
        .expect("echo");
    assert!(echo.status.success());
    assert_eq!(echo.stdout, b"hello\n");

    let cat = Command::new(compiled.path())
        .args(["cat", file.to_str().expect("utf8 path")])
        .output()
        .expect("cat");
    assert!(cat.status.success());
    assert_eq!(cat.stdout, binary);

    let started = Instant::now();
    let sleep = Command::new(compiled.path())
        .args(["sleep", "1"])
        .status()
        .expect("sleep");
    assert!(sleep.success());
    assert!(started.elapsed() >= Duration::from_millis(900));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn compile_utils() -> tempfile::NamedTempFile {
    let dir = tempfile::tempdir().expect("source dir");
    let source = dir.path().join("conformance_utils.c");
    std::fs::write(&source, include_bytes!("../fixtures/conformance_utils.c")).expect("write source");
    let output = tempfile::NamedTempFile::new().expect("temp file");
    let status = Command::new("xcrun")
        .args([
            "--sdk",
            "macosx",
            "clang",
            "-arch",
            "arm64",
            "-mmacosx-version-min=11.0",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
        ])
        .arg(source)
        .arg("-o")
        .arg(output.path())
        .status()
        .expect("compile conformance utils");
    assert!(status.success(), "conformance utils failed to compile");
    let sign = Command::new("codesign")
        .args(["--force", "--sign", "-", output.path().to_str().expect("utf8 output")])
        .status()
        .expect("sign conformance utils");
    assert!(sign.success(), "conformance utils failed to sign");
    output
}
