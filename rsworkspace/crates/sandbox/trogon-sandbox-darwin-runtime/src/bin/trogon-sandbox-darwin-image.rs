use std::io::Write;
use std::num::{NonZeroU16, NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Parser;
#[path = "trogon-sandbox-darwin-image/image_artifact.rs"]
mod image_artifact;
#[path = "trogon-sandbox-darwin-image/image_manifest.rs"]
mod image_manifest;
use image_artifact::ImageArtifact;
use image_manifest::ImageManifest;
use trogon_sandbox_contract::{Digest, OciImageRef, TenantId};
use trogon_sandbox_darwin_runtime::{
    ColdDiskSnapshots, GitRelay, MAX_MANIFEST_BYTES, ModelRelay, WorkspaceShare, digest_boot_file,
};

#[derive(Parser)]
#[command(about = "Create a worker manifest from local, operator-approved Darwin boot assets")]
struct Args {
    /// Fully qualified OCI image reference with a sha256 digest.
    #[arg(long)]
    image: String,
    /// Locally installed sandbox host executable.
    #[arg(long)]
    host: PathBuf,
    #[arg(long)]
    kernel: PathBuf,
    #[arg(long)]
    initrd: PathBuf,
    #[arg(long)]
    disk: PathBuf,
    /// WebAssembly core module used by the configured host.
    #[arg(long, requires = "packed_disk_digest")]
    module: Option<PathBuf>,
    /// Private Wasm RAM template captured before any lease credentials were delivered.
    #[arg(long, requires = "module")]
    ram_template: Option<PathBuf>,
    /// Packed disk content digest printed by trogon-sandbox-pack-disk.
    #[arg(long, requires = "module")]
    packed_disk_digest: Option<Digest>,
    /// JSON array of native tenant directory grants, with paths relative to the grant file.
    #[arg(long)]
    workspace_shares: Option<PathBuf>,
    /// The guest actor serves workspace-confined file operations.
    #[arg(long)]
    structured_file_ops: bool,
    /// The guest accepts a lease-specific declaration of application HTTP ports.
    #[arg(long)]
    application_preview: bool,
    /// Tenant that may request the isolated guest model relay.
    #[arg(long, requires = "model_relay_host_port")]
    model_relay_tenant: Option<String>,
    /// Port of the dedicated operator model relay listening on host IPv4 loopback.
    #[arg(long, requires = "model_relay_tenant")]
    model_relay_host_port: Option<NonZeroU16>,
    /// Tenant that may request the broker-owned Git relay.
    #[arg(long, requires = "git_relay_socket_root")]
    git_relay_tenant: Option<String>,
    /// Private directory shared with the broker for per-attempt Unix listeners.
    #[arg(long, requires = "git_relay_tenant")]
    git_relay_socket_root: Option<PathBuf>,
    /// Allow callers to request a native Metal compute device on this worker.
    #[arg(long)]
    metal: bool,
    /// Enable cold disk snapshots and retain each capture for this long.
    #[arg(long)]
    cold_snapshot_retention_seconds: Option<NonZeroU64>,
    /// Maximum retained native snapshots per tenant. Zero disables new captures.
    #[arg(long)]
    snapshot_max_count_per_tenant: Option<u64>,
    /// Maximum retained logical disk bytes per tenant. Zero disables new captures.
    #[arg(long)]
    snapshot_max_bytes_per_tenant: Option<u64>,
    #[arg(long, default_value = "")]
    boot_args: String,
    #[arg(long)]
    max_cpus: NonZeroU32,
    #[arg(long)]
    max_memory_mib: NonZeroU32,
    #[arg(long)]
    startup_seconds: NonZeroU32,
    /// Create a new manifest. Existing manifests are preserved.
    #[arg(long)]
    output: PathBuf,
}

fn artifact(path: &Path) -> Result<ImageArtifact> {
    let path = path.canonicalize()?;
    Ok(ImageArtifact {
        digest: digest_boot_file(&path)?,
        path,
    })
}

fn main() -> Result<()> {
    let args = Args::parse();
    let reference = OciImageRef::parse_unqualified(&args.image);
    ensure!(
        !reference.registry.is_empty() && !reference.repository.is_empty() && reference.digest.is_some(),
        "supply a fully qualified digest-pinned registry image"
    );
    let cold_snapshots = args.cold_snapshot_retention_seconds.is_some()
        || args.snapshot_max_count_per_tenant.is_some()
        || args.snapshot_max_bytes_per_tenant.is_some();
    let manifest = ImageManifest {
        image: reference,
        host: artifact(&args.host)?,
        disk: artifact(&args.disk)?,
        kernel: artifact(&args.kernel)?,
        initrd: artifact(&args.initrd)?,
        module: args.module.as_deref().map(artifact).transpose()?,
        ram_template: args.ram_template.as_deref().map(artifact).transpose()?,
        packed_disk_digest: args.packed_disk_digest,
        boot_args: args.boot_args,
        max_cpus: args.max_cpus,
        max_memory_mib: args.max_memory_mib,
        startup_seconds: args.startup_seconds,
        shares: args
            .workspace_shares
            .as_deref()
            .map(WorkspaceShare::load_grants)
            .transpose()?,
        structured_file_ops: args.structured_file_ops.then_some(true),
        application_preview: args.application_preview.then_some(true),
        model_relay: args
            .model_relay_tenant
            .zip(args.model_relay_host_port)
            .map(|(tenant, port)| TenantId::new(tenant).map(|tenant| ModelRelay::new(tenant, port)))
            .transpose()?,
        git_relay: args
            .git_relay_tenant
            .zip(args.git_relay_socket_root)
            .map(|(tenant, socket_root)| -> Result<GitRelay> {
                Ok(GitRelay {
                    tenant: TenantId::new(tenant)?,
                    socket_root: socket_root.canonicalize()?,
                })
            })
            .transpose()?,
        metal: args.metal.then_some(true),
        cold_disk_snapshots: cold_snapshots.then_some(ColdDiskSnapshots {
            retention_seconds: args.cold_snapshot_retention_seconds,
            max_snapshots_per_tenant: args.snapshot_max_count_per_tenant,
            max_bytes_per_tenant: args.snapshot_max_bytes_per_tenant,
        }),
    };
    manifest.validate_wasm()?;
    let parent = args
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, &manifest)?;
    file.write_all(b"\n")?;
    ensure!(
        file.as_file().metadata()?.len() <= MAX_MANIFEST_BYTES,
        "manifest is too large"
    );
    file.as_file().sync_all()?;
    file.persist_noclobber(args.output)
        .context("could not create worker manifest")?;
    Ok(())
}
