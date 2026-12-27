use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use sha2::{Digest as _, Sha256};
use trogon_sandbox_contract::Digest;
use wasmkernel_sandbox::KernelSet;

use crate::constants::{IMAGE_FILE, KERNEL_FILE, MAX_SHA256SUMS_BYTES, SUMS_FILE};
use crate::kernels_error::KernelsError;

/// The kernel set in `folder`, whose `SHA256SUMS` must have the digest `expected`.
///
/// The hashes come from the bytes that were checked and not from a second read, so that one digest pins both files.
/// wasmkernel hashes the files themselves when the sandbox starts.
pub(crate) fn load(folder: &Path, expected: &Digest) -> Result<KernelSet, KernelsError> {
    let sums = folder.join(SUMS_FILE);
    let mut text = Vec::new();
    File::open(&sums)
        .and_then(|file| file.take(MAX_SHA256SUMS_BYTES).read_to_end(&mut text))
        .map_err(|source| KernelsError::Io { path: sums, source })?;
    let got = Digest::from_sha256(Sha256::digest(&text).into());
    if got != *expected {
        return Err(KernelsError::Digest {
            got,
            expected: expected.clone(),
        });
    }
    let text = String::from_utf8_lossy(&text);
    let listed = |name| listed(&text, name).ok_or(KernelsError::NotListed(name));
    Ok(KernelSet::new(
        folder.join(KERNEL_FILE),
        listed(KERNEL_FILE)?,
        folder.join(IMAGE_FILE),
        listed(IMAGE_FILE)?,
    )?)
}

/// The hash of `name`. A line of `sha256sum` is 64 hex digits, a space, a space or `*`, and the file's name.
fn listed<'a>(sums: &'a str, name: &str) -> Option<&'a str> {
    for line in sums.lines() {
        if let Some((hash, " " | "*", file)) = columns(line)
            && file == name
        {
            return Some(hash);
        }
    }
    None
}

fn columns(line: &str) -> Option<(&str, &str, &str)> {
    let (hash, rest) = line.split_once(' ')?;
    let (mode, file) = rest.split_at_checked(1)?;
    Some((hash, mode, file))
}

#[cfg(test)]
mod tests;
