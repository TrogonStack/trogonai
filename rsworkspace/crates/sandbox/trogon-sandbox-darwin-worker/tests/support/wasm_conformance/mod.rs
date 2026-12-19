use anyhow::{Context, Result, ensure};
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use trogon_sandbox_protocol::nats_transfer::MAX_TRANSFER_BYTES;

pub const UTILS_ENV: &str = "TROGON_SANDBOX_TEST_DARWIN_CONFORMANCE_UTILS";
pub const GUEST_UTILS_PATH: &str = "/tmp/conformance-utils";

pub fn load(mode: &str, utils: Option<&OsStr>) -> Result<Option<Vec<u8>>> {
    ensure!(
        matches!(mode, "native" | "wasm"),
        "Darwin conformance mode must be native or wasm"
    );
    if mode == "native" {
        return Ok(None);
    }
    let path = utils.context(format!(
        "Wasm Darwin conformance requires {UTILS_ENV} to point to the guest-linked arm64 conformance utility"
    ))?;
    ensure!(
        !path.is_empty(),
        "Wasm Darwin conformance requires a nonempty {UTILS_ENV}"
    );
    let path = Path::new(path);
    let metadata = path.metadata().with_context(|| format!("stat {UTILS_ENV}"))?;
    ensure!(metadata.is_file(), "{UTILS_ENV} must point to a regular file");
    let limit = MAX_TRANSFER_BYTES as u64;
    ensure!(metadata.len() <= limit, "{UTILS_ENV} exceeds the transfer limit");
    let file = File::open(path).with_context(|| format!("open {UTILS_ENV}"))?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {UTILS_ENV}"))?;
    ensure!(
        bytes.len() <= MAX_TRANSFER_BYTES,
        "{UTILS_ENV} exceeds the transfer limit"
    );
    ensure_macho_arm64(&bytes)?;
    Ok(Some(bytes))
}

fn ensure_macho_arm64(bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() >= 32, "conformance utility has a truncated Mach-O header");
    let magic = u32::from_le_bytes(bytes[0..4].try_into()?);
    ensure!(
        magic == 0xfeed_facf,
        "conformance utility is not a 64-bit Mach-O executable"
    );
    let cpu = u32::from_le_bytes(bytes[4..8].try_into()?);
    ensure!(
        cpu == 0x0100_000c,
        "conformance utility is not an ARM64 Mach-O executable"
    );
    let file_type = u32::from_le_bytes(bytes[12..16].try_into()?);
    ensure!(file_type == 2, "conformance utility must be a Mach-O executable");
    Ok(())
}
