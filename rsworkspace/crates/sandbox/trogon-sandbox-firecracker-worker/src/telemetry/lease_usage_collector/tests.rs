use std::path::Path;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PRESSURE: &str = "some avg10=0.00 avg60=0.00 avg300=0.00 total=250000\n\
full avg10=0.00 avg60=0.00 avg300=0.00 total=125000\n";

/// Writes a lease's VMM cgroup under `root`, the way the jailer lays it out.
fn lease(root: &Path, name: &str, usage_usec: u64, pressure: bool) -> Result<(), std::io::Error> {
    let vm = root.join(name).join("vm");
    std::fs::create_dir_all(&vm)?;
    std::fs::write(
        vm.join("cpu.stat"),
        format!("usage_usec {usage_usec}\nnr_throttled 3\nthrottled_usec 1500000\n"),
    )?;
    if pressure {
        std::fs::write(vm.join("cpu.pressure"), PRESSURE)?;
        std::fs::write(vm.join("memory.pressure"), PRESSURE)?;
    }
    Ok(())
}

fn scrape(registry: &Registry) -> Result<String, prometheus::Error> {
    prometheus::TextEncoder::new().encode_to_string(&registry.gather())
}

#[test]
fn off_registers_nothing() -> TestResult {
    let root = tempfile::tempdir()?;
    lease(root.path(), "lease-a", 2_000_000, true)?;
    let registry = Registry::new();
    LeaseUsageCollector::register(&registry, root.path().to_path_buf(), LeaseTelemetry::Off)?;
    assert!(registry.gather().is_empty());
    Ok(())
}

#[test]
fn each_lease_cgroup_is_exported_under_its_lease() -> TestResult {
    let root = tempfile::tempdir()?;
    lease(root.path(), "lease-a", 2_500_000, true)?;
    lease(root.path(), "lease-b", 750_000, false)?;
    let registry = Registry::new();
    LeaseUsageCollector::register(&registry, root.path().to_path_buf(), LeaseTelemetry::Cgroup)?;

    let text = scrape(&registry)?;
    for line in [
        r#"sandbox_firecracker_lease_cpu_usage_seconds_total{lease="lease-a"} 2.5"#,
        r#"sandbox_firecracker_lease_cpu_usage_seconds_total{lease="lease-b"} 0.75"#,
        r#"sandbox_firecracker_lease_cpu_throttled_seconds_total{lease="lease-a"} 1.5"#,
        r#"sandbox_firecracker_lease_cpu_pressure_stalled_seconds_total{lease="lease-a"} 0.25"#,
        r#"sandbox_firecracker_lease_memory_pressure_stalled_seconds_total{lease="lease-a",share="some"} 0.25"#,
        r#"sandbox_firecracker_lease_memory_pressure_stalled_seconds_total{lease="lease-a",share="full"} 0.125"#,
    ] {
        assert!(text.contains(line), "missing {line} in\n{text}");
    }
    assert!(
        !text.contains(r#"pressure_stalled_seconds_total{lease="lease-b""#),
        "a kernel without PSI must not report zero stall\n{text}"
    );
    assert!(!text.contains("vcpu"), "cgroup mode opens no hardware counters\n{text}");
    Ok(())
}

#[test]
fn children_without_a_vmm_cgroup_are_not_leases() -> TestResult {
    let root = tempfile::tempdir()?;
    lease(root.path(), "lease-a", 1_000_000, false)?;
    // The worker's own delegated subgroup lives beside the leases.
    std::fs::create_dir_all(root.path().join("worker"))?;
    std::fs::write(root.path().join("worker").join("cpu.stat"), "usage_usec 99\n")?;
    std::fs::write(root.path().join("cgroup.procs"), "")?;
    let registry = Registry::new();
    LeaseUsageCollector::register(&registry, root.path().to_path_buf(), LeaseTelemetry::Cgroup)?;

    let text = scrape(&registry)?;
    assert!(text.contains(r#"{lease="lease-a"}"#), "{text}");
    assert!(!text.contains("worker"), "{text}");
    Ok(())
}

#[test]
fn a_released_lease_stops_appearing() -> TestResult {
    let root = tempfile::tempdir()?;
    lease(root.path(), "lease-a", 1_000_000, false)?;
    lease(root.path(), "lease-b", 1_000_000, false)?;
    let registry = Registry::new();
    LeaseUsageCollector::register(&registry, root.path().to_path_buf(), LeaseTelemetry::Cgroup)?;
    assert!(scrape(&registry)?.contains(r#"lease="lease-b""#));

    std::fs::remove_dir_all(root.path().join("lease-b"))?;
    let text = scrape(&registry)?;
    assert!(text.contains(r#"lease="lease-a""#), "{text}");
    assert!(!text.contains(r#"lease="lease-b""#), "{text}");
    Ok(())
}

#[test]
fn a_missing_cgroup_parent_scrapes_empty() -> TestResult {
    let root = tempfile::tempdir()?;
    let registry = Registry::new();
    LeaseUsageCollector::register(&registry, root.path().join("not-created-yet"), LeaseTelemetry::Cgroup)?;
    assert!(registry.gather().is_empty());
    Ok(())
}

#[test]
fn the_collector_sits_beside_the_other_worker_metrics() -> TestResult {
    let root = tempfile::tempdir()?;
    lease(root.path(), "lease-a", 1_000_000, false)?;
    let registry = Registry::new();
    crate::spoof_metrics::register(&registry)?;
    LeaseUsageCollector::register(&registry, root.path().to_path_buf(), LeaseTelemetry::Cgroup)?;
    let text = scrape(&registry)?;
    assert!(text.contains("sandbox_firecracker_spoofed_frames_total"), "{text}");
    assert!(
        text.contains("sandbox_firecracker_lease_cpu_usage_seconds_total"),
        "{text}"
    );
    Ok(())
}

#[cfg(not(target_os = "linux"))]
#[test]
fn hardware_counters_are_refused_off_linux() -> TestResult {
    let root = tempfile::tempdir()?;
    let result = LeaseUsageCollector::new(root.path().to_path_buf(), LeaseTelemetry::Hardware);
    assert!(matches!(result, Err(LeaseUsageError::HardwareCountersUnsupported)));
    Ok(())
}

#[test]
fn a_cgroup_parent_that_cannot_be_listed_scrapes_empty_instead_of_failing() -> TestResult {
    let dir = tempfile::tempdir()?;
    let not_a_directory = dir.path().join("parent");
    std::fs::write(&not_a_directory, "")?;
    let registry = Registry::new();
    LeaseUsageCollector::register(&registry, not_a_directory, LeaseTelemetry::Cgroup)?;
    assert!(registry.gather().is_empty());
    Ok(())
}

#[test]
fn an_error_while_listing_children_fails_the_whole_listing() -> TestResult {
    let root = tempfile::tempdir()?;
    lease(root.path(), "lease-a", 1_000_000, false)?;
    let children = vec![
        Ok((std::ffi::OsString::from("lease-a"), root.path().join("lease-a"))),
        Err(std::io::Error::other("entry vanished mid-listing")),
    ];
    assert!(leases_in(children.into_iter()).is_err());
    let complete = vec![Ok((std::ffi::OsString::from("lease-a"), root.path().join("lease-a")))];
    assert_eq!(
        leases_in(complete.into_iter())?,
        vec![("lease-a".to_owned(), root.path().join("lease-a").join("vm"))]
    );
    Ok(())
}
