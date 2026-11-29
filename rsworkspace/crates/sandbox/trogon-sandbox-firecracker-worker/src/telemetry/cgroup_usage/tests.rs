use super::*;

const CPU_STAT: &str = "usage_usec 81234567\nuser_usec 80000000\nsystem_usec 1234567\n\
nr_periods 410\nnr_throttled 12\nthrottled_usec 345678\nnr_bursts 0\nburst_usec 0\n";
const CPU_PRESSURE: &str = "some avg10=1.50 avg60=0.75 avg300=0.20 total=30123\n\
full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
const MEMORY_PRESSURE: &str = "some avg10=0.00 avg60=0.00 avg300=0.00 total=4567\n\
full avg10=0.00 avg60=0.00 avg300=0.00 total=890\n";

fn cgroup(files: &[(&str, &str)]) -> Result<tempfile::TempDir, std::io::Error> {
    let dir = tempfile::tempdir()?;
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text)?;
    }
    Ok(dir)
}

#[test]
fn reads_cpu_accounting_and_both_pressure_files() -> Result<(), Box<dyn std::error::Error>> {
    let dir = cgroup(&[
        ("cpu.stat", CPU_STAT),
        ("cpu.pressure", CPU_PRESSURE),
        ("memory.pressure", MEMORY_PRESSURE),
    ])?;
    assert_eq!(
        CgroupUsage::read(dir.path())?,
        CgroupUsage {
            cpu_usage_usec: 81_234_567,
            cpu_throttled_usec: 345_678,
            cpu_some_stalled_usec: Some(30_123),
            memory_some_stalled_usec: Some(4_567),
            memory_full_stalled_usec: Some(890),
        }
    );
    Ok(())
}

#[test]
fn a_kernel_without_psi_leaves_the_pressure_totals_out() -> Result<(), Box<dyn std::error::Error>> {
    let dir = cgroup(&[("cpu.stat", CPU_STAT)])?;
    let usage = CgroupUsage::read(dir.path())?;
    assert_eq!(usage.cpu_usage_usec, 81_234_567);
    assert_eq!(usage.cpu_some_stalled_usec, None);
    assert_eq!(usage.memory_some_stalled_usec, None);
    assert_eq!(usage.memory_full_stalled_usec, None);
    Ok(())
}

#[test]
fn a_removed_cgroup_cannot_be_read() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    assert!(CgroupUsage::read(&dir.path().join("gone")).is_err());
    Ok(())
}

#[test]
fn a_cpu_stat_without_throttling_fields_reads_as_never_throttled() -> Result<(), Box<dyn std::error::Error>> {
    let dir = cgroup(&[("cpu.stat", "usage_usec 10\nuser_usec 7\nsystem_usec 3\n")])?;
    let usage = CgroupUsage::read(dir.path())?;
    assert_eq!((usage.cpu_usage_usec, usage.cpu_throttled_usec), (10, 0));
    Ok(())
}

#[test]
fn a_key_is_matched_whole_not_by_prefix() {
    assert_eq!(stat_field("usage_usec_extra 5\nusage_usec 9\n", "usage_usec"), Some(9));
    assert_eq!(stat_field("nr_throttled 4\n", "throttled_usec"), None);
}
