use std::net::Ipv4Addr;
use std::num::{NonZeroU16, NonZeroU32, NonZeroUsize};
use std::path::PathBuf;

use clap::Parser;

#[derive(Parser)]
pub(crate) struct Doctor {
    #[arg(long)]
    pub(crate) doctor: bool,
}

#[derive(Parser)]
#[command(
    about = "Boot a private ARM64 Darwin machine for a sandbox lease",
    after_help = "Run --doctor to check native Apple Virtualization support."
)]
pub(crate) struct Args {
    #[arg(long)]
    pub(crate) kernel: PathBuf,
    #[arg(long)]
    pub(crate) initrd: PathBuf,
    /// Immutable base disk. The guest receives a private writable copy.
    #[arg(long)]
    pub(crate) disk: PathBuf,
    /// Private parent directory owned by the worker for this lease.
    #[arg(long)]
    pub(crate) state_dir: PathBuf,
    /// Optional read-only block device for lease-specific bootstrap data.
    #[arg(long)]
    pub(crate) control_disk: Option<PathBuf>,
    #[arg(long, default_value = "")]
    pub(crate) boot_args: String,
    #[arg(long, default_value = "1")]
    pub(crate) cpus: NonZeroUsize,
    #[arg(long, default_value = "512")]
    pub(crate) memory_mib: NonZeroU32,
    /// Worker-owned private directory for cold disk snapshots of this lease.
    #[arg(long)]
    pub(crate) snapshot_dir: Option<PathBuf>,
    /// New private UART log file, for operator-controlled guest image diagnostics.
    #[arg(long)]
    pub(crate) serial_log: Option<PathBuf>,
    /// Worker-authorized live directory. Mounted by the guest using tag "workspace".
    #[arg(long, requires_all = ["share_device", "share_inode"])]
    pub(crate) share_dir: Option<PathBuf>,
    #[arg(long, requires = "share_dir")]
    pub(crate) share_device: Option<u64>,
    #[arg(long, requires = "share_dir")]
    pub(crate) share_inode: Option<u64>,
    #[arg(long, requires = "share_dir")]
    pub(crate) share_writable: bool,
    /// Attach the bounded Metal compute device to a compatible operator image.
    #[arg(long, conflicts_with = "snapshot_dir")]
    pub(crate) metal: bool,
    /// Static address on the guest's isolated Ethernet segment.
    #[arg(long, default_value = "192.0.2.2")]
    pub(crate) guest_ipv4: Ipv4Addr,
    /// Address of the worker endpoint on the isolated Ethernet segment.
    #[arg(long, default_value = "192.0.2.1")]
    pub(crate) host_ipv4: Ipv4Addr,
    #[arg(long, default_value = "8110")]
    pub(crate) guest_agent_port: NonZeroU16,
    #[arg(long, requires = "model_relay_host_port", conflicts_with = "snapshot_dir")]
    pub(crate) model_relay_guest_port: Option<NonZeroU16>,
    #[arg(long, requires = "model_relay_guest_port")]
    pub(crate) model_relay_host_port: Option<NonZeroU16>,
    #[arg(long, requires = "git_fetch_relay_port", conflicts_with = "snapshot_dir")]
    pub(crate) git_fetch_relay_socket: Option<PathBuf>,
    #[arg(long, requires = "git_fetch_relay_socket")]
    pub(crate) git_fetch_relay_port: Option<NonZeroU16>,
    #[arg(long, requires = "git_push_relay_port", conflicts_with = "snapshot_dir")]
    pub(crate) git_push_relay_socket: Option<PathBuf>,
    #[arg(long, requires = "git_push_relay_socket")]
    pub(crate) git_push_relay_port: Option<NonZeroU16>,
}
