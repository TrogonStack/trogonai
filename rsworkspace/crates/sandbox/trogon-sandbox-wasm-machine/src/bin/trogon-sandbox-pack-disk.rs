use clap::Parser;
use std::path::PathBuf;
use trogon_sandbox_wasm_machine::{DiskImportError, pack_raw_disk};

#[derive(Parser)]
#[command(about = "Create an immutable sparse Wasm disk from a raw guest image")]
struct Args {
    /// Path to a quiescent, sector-aligned raw disk file.
    #[arg(long)]
    input: PathBuf,
    /// New directory for disk.json and its chunks.
    #[arg(long)]
    output: PathBuf,
    /// Power-of-two chunk size in bytes, from 4096 to 4194304.
    #[arg(long, default_value_t = 262144)]
    chunk_bytes: u32,
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "This function writes the established CLI output rather than service telemetry."
    )
)]
fn main() -> Result<(), DiskImportError> {
    let args = Args::parse();
    let digest = pack_raw_disk(&args.input, &args.output, args.chunk_bytes)?;
    println!("sha256:{}", hex::encode(digest));
    Ok(())
}
