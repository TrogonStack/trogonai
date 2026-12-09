use std::ffi::CString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use nix::{
    fcntl::{OFlag, openat},
    libc,
    sys::stat::Mode,
};
use tokio::process::Command;

pub use super::resource_limits::{CpuTimeLimit, MemoryLimit, ProcessLimit, ResourceLimits};

use super::constants::{
    CGROUP_MOUNT, CPU_PERIOD_MICROS, RELEASE_RETRY_INTERVAL, REMOVE_RETRIES, REMOVE_RETRY_INTERVAL,
};

#[cfg(any(target_os = "linux", test))]
mod receipt;
#[cfg(target_os = "linux")]
pub(crate) use receipt::CgroupReceipt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitMechanism {
    CgroupV2,
    Rlimit,
}

impl fmt::Display for LimitMechanism {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CgroupV2 => f.write_str("cgroup-v2"),
            Self::Rlimit => f.write_str("rlimit"),
        }
    }
}

#[derive(Debug, Clone)]
struct CgroupDelegation {
    leases: PathBuf,
    cpu: bool,
}

impl CgroupDelegation {
    fn detect() -> Option<Self> {
        let own = own_cgroup()?;
        Self::claim(&own).ok()
    }

    /// Controllers can only be enabled for children of a cgroup that holds no
    /// processes, so a worker that shares its cgroup with other processes
    /// moves into a `worker` leaf first.
    fn claim(base: &Path) -> io::Result<Self> {
        let controllers = fs::read_to_string(base.join("cgroup.controllers"))?;
        let available: Vec<&str> = controllers.split_whitespace().collect();
        if !(available.contains(&"memory") && available.contains(&"pids")) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "memory and pids controllers are not delegated",
            ));
        }
        let cpu = available.contains(&"cpu");
        let wanted = if cpu { "+memory +pids +cpu" } else { "+memory +pids" };

        let leases = base.join("leases");
        create_dir_if_missing(&leases)?;

        let subtree = base.join("cgroup.subtree_control");
        if fs::write(&subtree, wanted).is_err() {
            let worker = base.join("worker");
            create_dir_if_missing(&worker)?;
            fs::write(worker.join("cgroup.procs"), std::process::id().to_string())?;
            fs::write(&subtree, wanted)?;
        }
        fs::write(leases.join("cgroup.subtree_control"), wanted)?;

        Ok(Self { leases, cpu })
    }
}

/// `cpu.max` quota per [`CPU_PERIOD_MICROS`] period for a share given in
/// thousandths of a vCPU. The kernel rejects a quota under 1000 microseconds.
fn cpu_quota_micros(vcpu_millis: u32) -> u32 {
    (u64::from(vcpu_millis) * u64::from(CPU_PERIOD_MICROS) / 1000).clamp(1000, u64::from(u32::MAX)) as u32
}

fn create_dir_if_missing(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

fn own_cgroup() -> Option<PathBuf> {
    let table = fs::read_to_string("/proc/self/cgroup").ok()?;
    let relative = table.lines().find_map(|line| line.strip_prefix("0::"))?;
    Some(Path::new(CGROUP_MOUNT).join(relative.trim_start_matches('/')))
}

#[derive(Debug, Clone)]
pub struct ResourceEnforcer {
    cgroup: Option<CgroupDelegation>,
}

impl ResourceEnforcer {
    pub fn detect() -> Self {
        static DELEGATION: OnceLock<Option<CgroupDelegation>> = OnceLock::new();
        Self {
            cgroup: DELEGATION.get_or_init(CgroupDelegation::detect).clone(),
        }
    }

    pub fn rlimit_only() -> Self {
        Self { cgroup: None }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn in_delegation(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let own = own_cgroup()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "current cgroup is unavailable"))?
            .canonicalize()?;
        if own != root && own != root.join("worker") {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "worker is outside its configured cgroup delegation",
            ));
        }
        Ok(Self {
            cgroup: Some(CgroupDelegation::claim(&root)?),
        })
    }

    pub fn mechanism(&self) -> LimitMechanism {
        match self.cgroup {
            Some(_) => LimitMechanism::CgroupV2,
            None => LimitMechanism::Rlimit,
        }
    }

    /// A per-lease CPU share can only be enforced through the cgroup `cpu`
    /// controller; rlimits only bound CPU time.
    pub fn enforces_cpu_quota(&self) -> bool {
        self.cgroup.as_ref().is_some_and(|c| c.cpu)
    }

    pub fn lease_root(&self) -> Option<&Path> {
        self.cgroup.as_ref().map(|c| c.leases.as_path())
    }

    pub fn prepare(&self, limits: &ResourceLimits) -> io::Result<PreparedLimits> {
        self.check_cpu_quota(limits)?;
        let mut rlimits = Vec::new();
        let mut processes = None;
        if let Some(cpu) = limits.cpu_time {
            let seconds = u64::from(cpu.seconds());
            rlimits.push(RlimitSetting::new(libc::RLIMIT_CPU as _, seconds, seconds + 1));
        }

        let cgroup = match &self.cgroup {
            Some(delegation) => Some(match &limits.shared_cgroup {
                Some(path) => LeaseCgroup::join(path)?,
                None => LeaseCgroup::create(delegation, limits)?,
            }),
            None => {
                if let Some(memory) = limits.memory {
                    let bytes = memory.bytes();
                    rlimits.push(RlimitSetting::new(libc::RLIMIT_DATA as _, bytes, bytes));
                }
                processes = Some(u64::from(limits.processes.count()));
                None
            }
        };

        let procs = cgroup.as_ref().map(LeaseCgroup::procs_path).transpose()?;
        Ok(PreparedLimits {
            cgroup,
            procs,
            rlimits,
            processes,
        })
    }

    fn check_cpu_quota(&self, limits: &ResourceLimits) -> io::Result<()> {
        if limits.vcpu_millis.is_some() && !self.enforces_cpu_quota() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "a vCPU share needs the cgroup cpu controller, which is not available to this worker",
            ));
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn configure_owned(&self, guard: &LimitGuard, limits: &ResourceLimits) -> io::Result<()> {
        self.check_cpu_quota(limits)?;
        let delegation = self
            .cgroup
            .as_ref()
            .ok_or_else(|| io::Error::other("no cgroup delegation"))?;
        let cgroup = guard
            .cgroup
            .as_ref()
            .ok_or_else(|| io::Error::other("lease cgroup is absent"))?;
        let owned = cgroup
            .owned
            .as_ref()
            .ok_or_else(|| io::Error::other("lease does not own its cgroup"))?;
        if cgroup.path.parent() != Some(delegation.leases.as_path()) {
            return Err(io::Error::other("lease cgroup belongs to a different delegation"));
        }
        cgroup.require_identity(owned)?;
        cgroup.configure(delegation, limits)
    }
}

#[derive(Debug, Clone, Copy)]
struct RlimitSetting {
    resource: libc::c_int,
    soft: u64,
    hard: u64,
}

impl RlimitSetting {
    fn new(resource: libc::c_int, soft: u64, hard: u64) -> Self {
        Self { resource, soft, hard }
    }
}

pub struct PreparedLimits {
    cgroup: Option<LeaseCgroup>,
    procs: Option<CString>,
    rlimits: Vec<RlimitSetting>,
    processes: Option<u64>,
}

impl PreparedLimits {
    /// The process limit an rlimit has to enforce. [`Self::install`] leaves
    /// it out: it counts the user's tasks in the user namespace it is set
    /// in, so it is set on the sandbox once that has its own.
    pub fn rlimit_processes(&self) -> Option<u64> {
        self.processes
    }

    pub fn install(&self, cmd: &mut Command) {
        let procs = self.procs.clone();
        let rlimits = self.rlimits.clone();
        unsafe {
            cmd.pre_exec(move || {
                if let Some(path) = &procs {
                    join_cgroup(path)?;
                }
                for setting in &rlimits {
                    let limit = libc::rlimit {
                        rlim_cur: setting.soft as libc::rlim_t,
                        rlim_max: setting.hard as libc::rlim_t,
                    };
                    if libc::setrlimit(setting.resource as _, &limit) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }

    pub fn into_guard(self) -> LimitGuard {
        LimitGuard { cgroup: self.cgroup }
    }
}

fn join_cgroup(procs: &CString) -> io::Result<()> {
    unsafe {
        let fd = libc::open(procs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd == -1 {
            return Err(io::Error::last_os_error());
        }
        let written = libc::write(fd, b"0".as_ptr().cast(), 1);
        let result = if written == 1 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        };
        libc::close(fd);
        result
    }
}

#[derive(Default)]
pub struct LimitGuard {
    cgroup: Option<LeaseCgroup>,
}

impl LimitGuard {
    /// The cgroup this launch runs in, for a later launch to share its limits.
    pub fn cgroup_path(&self) -> Option<PathBuf> {
        self.cgroup.as_ref().map(|c| c.path.clone())
    }

    pub async fn release(mut self) {
        while let Err(error) = self.try_release().await {
            tracing::warn!(%error, "lease cgroup removal remains unconfirmed");
            tokio::time::sleep(RELEASE_RETRY_INTERVAL).await;
        }
    }

    async fn try_release(&mut self) -> io::Result<()> {
        if let Some(cgroup) = &mut self.cgroup {
            cgroup.remove().await?;
        }
        self.cgroup = None;
        Ok(())
    }
}

struct LeaseCgroup {
    path: PathBuf,
    /// Only the launch that created the cgroup can remove it.
    owned: Option<File>,
}

impl LeaseCgroup {
    fn create(delegation: &CgroupDelegation, limits: &ResourceLimits) -> io::Result<Self> {
        let path = delegation.leases.join(uuid::Uuid::now_v7().simple().to_string());
        fs::create_dir(&path)?;
        let directory = open_directory(&path);
        let owned = match directory {
            Ok(directory) => Some(directory),
            Err(error) => {
                let _ = fs::remove_dir(&path);
                return Err(error);
            }
        };
        let cgroup = Self { path, owned };
        cgroup.configure(delegation, limits)?;
        Ok(cgroup)
    }

    fn join(path: &Path) -> io::Result<Self> {
        if !path.join("cgroup.procs").is_file() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "the cgroup to share is gone"));
        }
        Ok(Self {
            path: path.to_path_buf(),
            owned: None,
        })
    }

    fn configure(&self, delegation: &CgroupDelegation, limits: &ResourceLimits) -> io::Result<()> {
        fs::write(self.path.join("pids.max"), limits.processes.count().to_string())?;
        if let Some(memory) = limits.memory {
            fs::write(self.path.join("memory.max"), memory.bytes().to_string())?;
            let _ = fs::write(self.path.join("memory.swap.max"), "0");
            let _ = fs::write(self.path.join("memory.oom.group"), "1");
        }
        if delegation.cpu {
            let quota = limits
                .vcpu_millis
                .map_or(CPU_PERIOD_MICROS, |m| cpu_quota_micros(m.get()));
            fs::write(self.path.join("cpu.max"), format!("{quota} {CPU_PERIOD_MICROS}"))?;
        }
        Ok(())
    }

    fn procs_path(&self) -> io::Result<CString> {
        CString::new(self.path.join("cgroup.procs").as_os_str().as_bytes()).map_err(io::Error::other)
    }

    fn require_identity(&self, owned: &File) -> io::Result<()> {
        let pinned = owned.metadata()?;
        let current = fs::symlink_metadata(&self.path)?;
        if !current.is_dir() || (pinned.dev(), pinned.ino()) != (current.dev(), current.ino()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "lease cgroup identity changed",
            ));
        }
        Ok(())
    }

    fn kill_all(owned: &File) -> io::Result<()> {
        let control = openat(
            owned,
            "cgroup.kill",
            OFlag::O_WRONLY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW,
            Mode::empty(),
        )?;
        File::from(control).write_all(b"1")
    }

    fn remove_if_empty(&self, owned: &File) -> io::Result<bool> {
        self.require_identity(owned)?;
        match fs::remove_dir(&self.path) {
            Ok(()) => Ok(true),
            Err(error)
                if error.raw_os_error() == Some(libc::EBUSY) || error.kind() == io::ErrorKind::DirectoryNotEmpty =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    async fn remove(&mut self) -> io::Result<()> {
        let Some(owned) = &self.owned else {
            return Ok(());
        };
        if self.remove_if_empty(owned)? {
            self.owned = None;
            return Ok(());
        }
        Self::kill_all(owned)?;
        for _ in 0..REMOVE_RETRIES {
            if self.remove_if_empty(owned)? {
                self.owned = None;
                return Ok(());
            }
            tokio::time::sleep(REMOVE_RETRY_INTERVAL).await;
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "lease cgroup remains populated",
        ))
    }
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

impl Drop for LeaseCgroup {
    fn drop(&mut self) {
        if let Some(owned) = &self.owned
            && self.require_identity(owned).is_ok()
        {
            let _ = Self::kill_all(owned);
            let _ = self.remove_if_empty(owned);
        }
    }
}

#[cfg(test)]
mod tests;
