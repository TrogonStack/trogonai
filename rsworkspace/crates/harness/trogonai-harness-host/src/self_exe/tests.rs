use std::path::Path;

use futures_executor::block_on;

use crate::memory::{FixedExecutable, MemoryFileSystem};
use crate::process_lineage::{ProcessId, ProcessLineage};
use crate::trace::Tracer;

use super::*;

struct FixedLineage {
    pid: ProcessId,
}

#[async_trait::async_trait]
impl ProcessLineage for FixedLineage {
    async fn table(&self) -> Result<Vec<crate::process_lineage::ProcessEntry>, crate::process_lineage::LineageError> {
        Err(crate::process_lineage::LineageError::Unsupported)
    }

    async fn process_group(&self, _pid: ProcessId) -> crate::process_lineage::ProcessGroupState {
        crate::process_lineage::ProcessGroupState::Unavailable
    }

    async fn signal(
        &self,
        _pid: ProcessId,
        _signal: crate::process_lineage::Signal,
    ) -> Result<(), crate::process_lineage::SignalError> {
        Err(crate::process_lineage::SignalError::Refused(String::from(
            "not used in these tests",
        )))
    }

    async fn signal_group(
        &self,
        _pid: ProcessId,
        _signal: crate::process_lineage::Signal,
    ) -> Result<(), crate::process_lineage::SignalError> {
        Err(crate::process_lineage::SignalError::Refused(String::from(
            "not used in these tests",
        )))
    }

    fn own_pid(&self) -> Option<ProcessId> {
        Some(self.pid)
    }
}

fn tracer() -> Tracer {
    Tracer::disabled()
}

#[test]
fn reexec_on_linux_names_proc_self_exe() {
    let path = path_for_reexec(&FixedExecutable::at("/ignored"), OperatingSystem::Linux, None)
        .expect("linux re-exec does not ask the platform");

    assert_eq!(path, Path::new(LINUX_SELF_EXE));
}

#[test]
fn reexec_off_linux_asks_the_running_executable() {
    let path = path_for_reexec(
        &FixedExecutable::at("/opt/trogonai/bin/trogonai"),
        OperatingSystem::MacOs,
        None,
    )
    .expect("the double names a path");

    assert_eq!(path, Path::new("/opt/trogonai/bin/trogonai"));
}

#[test]
fn a_test_override_wins_over_the_production_branch() {
    let path = path_for_reexec(
        &FixedExecutable::at("/ignored"),
        OperatingSystem::Linux,
        Some(Path::new("/build/trogonai")),
    )
    .expect("an override is always accepted");

    assert_eq!(path, Path::new("/build/trogonai"));
}

#[test]
fn peer_reexec_prefers_an_on_disk_path_that_still_opens() {
    let files = MemoryFileSystem::new().with_file("/bin/trogonai", "binary");
    let lineage = FixedLineage {
        pid: ProcessId::new(42).expect("a test pid"),
    };

    let peer = block_on(path_for_peer_reexec(
        &FixedExecutable::at("/bin/trogonai"),
        &files,
        &lineage,
        &tracer(),
        OperatingSystem::Linux,
        None,
    ))
    .expect("the on-disk path opens");

    assert_eq!(peer, Path::new("/bin/trogonai"));
}

#[test]
fn peer_reexec_falls_back_when_the_on_disk_name_is_gone() {
    let files = MemoryFileSystem::new();
    let lineage = FixedLineage {
        pid: ProcessId::new(42).expect("a test pid"),
    };

    let peer = block_on(path_for_peer_reexec(
        &FixedExecutable::at("/bin/trogonai"),
        &files,
        &lineage,
        &tracer(),
        OperatingSystem::Linux,
        None,
    ))
    .expect("procfs is always named");

    assert_eq!(peer, Path::new("/proc/42/exe"));
}

#[test]
fn peer_reexec_off_linux_asks_the_running_executable() {
    let files = MemoryFileSystem::new();
    let lineage = FixedLineage {
        pid: ProcessId::new(1).expect("a test pid"),
    };

    let peer = block_on(path_for_peer_reexec(
        &FixedExecutable::at("/opt/trogonai/bin/trogonai"),
        &files,
        &lineage,
        &tracer(),
        OperatingSystem::MacOs,
        None,
    ))
    .expect("the double names a path");

    assert_eq!(peer, Path::new("/opt/trogonai/bin/trogonai"));
}

#[test]
fn on_disk_probe_rejects_a_relative_name() {
    let files = MemoryFileSystem::new().with_file("/w/trogonai-probe", "binary");

    let opens = block_on(on_disk_path_is_executable(&files, Path::new("/w/trogonai-probe")));
    let relative = block_on(on_disk_path_is_executable(&files, Path::new("trogonai")));

    assert!(opens);
    assert!(!relative);
}

#[test]
fn on_disk_probe_rejects_a_replaced_binary() {
    let files = MemoryFileSystem::new().with_file("/w/trogonai-probe", "binary");
    assert!(block_on(on_disk_path_is_executable(
        &files,
        Path::new("/w/trogonai-probe")
    )));

    block_on(files.remove(Path::new("/w/trogonai-probe"))).expect("the probe file is removed");

    assert!(!block_on(on_disk_path_is_executable(
        &files,
        Path::new("/w/trogonai-probe")
    )));
}

#[test]
fn same_file_compares_device_and_inode() {
    let files = MemoryFileSystem::new()
        .with_file("/w/one", "same")
        .with_hard_link("/w/one", "/w/two");

    assert!(block_on(same_file(&files, Path::new("/w/one"), Path::new("/w/two"))));
    assert!(!block_on(same_file(
        &files,
        Path::new("/w/one"),
        Path::new("/w/missing")
    )));
}

#[test]
fn test_product_exe_reads_a_nonempty_environment_binding() {
    let environment = crate::MapEnvironment::new().with(TEST_PRODUCT_EXE_VAR, "/build/product/trogonai");

    assert_eq!(
        test_product_exe_from(&environment),
        Some(PathBuf::from("/build/product/trogonai"))
    );
}

#[test]
fn test_product_exe_ignores_an_empty_binding() {
    let environment = crate::MapEnvironment::new().with(TEST_PRODUCT_EXE_VAR, "");

    assert_eq!(test_product_exe_from(&environment), None);
}

#[test]
fn peer_reexec_path_prefers_a_name_that_outlives_this_process() {
    let files = MemoryFileSystem::new();
    let lineage = FixedLineage {
        pid: ProcessId::new(99).expect("a test pid"),
    };

    let peer = block_on(production_path_for_peer_reexec(
        &FixedExecutable::unknown(),
        &files,
        &lineage,
        &tracer(),
        OperatingSystem::Linux,
    ))
    .expect("procfs is named when the executable is unknown");

    assert_eq!(peer, Path::new("/proc/99/exe"));
}
