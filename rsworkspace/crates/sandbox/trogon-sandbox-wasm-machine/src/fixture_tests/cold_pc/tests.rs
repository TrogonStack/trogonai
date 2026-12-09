use super::*;

fn location(pc: u64, instructions: u64) -> ExecutionLocation {
    ExecutionLocation {
        program_counter: pc,
        instructions,
        instruction: None,
    }
}

#[test]
fn windows_roll_and_rank_bounded_program_counters() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("pc.json");
    let mut histogram = PcHistogram::open(&path);
    histogram.observe_at(Duration::ZERO, || Ok(location(0x1000, 10)));
    histogram.observe_at(Duration::from_secs(1), || Ok(location(0x1000, 20)));
    histogram.observe_at(Duration::from_secs(2), || Ok(location(0x1040, 30)));
    histogram.observe_at(Duration::from_secs(31), || Ok(location(0x2000, 40)));
    histogram.finish()?;

    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
    assert_eq!(record["schema"], "standalone-cold-pc-histogram-v1");
    assert_eq!(record["truncated"], false);
    let windows = record["windows"].as_array().ok_or("windows")?;
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0]["samples"], 3);
    assert_eq!(windows[0]["retired_first"], "10");
    assert_eq!(windows[0]["retired_last"], "30");
    assert_eq!(windows[0]["top"][0]["pc"], "4096");
    assert_eq!(windows[0]["top"][0]["count"], 2);
    assert_eq!(windows[0]["top"][1]["pc"], "4160");
    assert_eq!(windows[1]["samples"], 1);
    assert_eq!(windows[1]["top"][0]["pc"], "8192");
    Ok(())
}

#[test]
fn distinct_program_counters_are_bounded_and_excess_samples_are_counted() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("pc.json");
    let mut histogram = PcHistogram::open(&path);
    for index in 0..(MAX_TRACKED_PCS as u64 + 25) {
        histogram.observe_at(Duration::ZERO, || Ok(location(0x4000 + index, index)));
    }
    histogram.finish()?;

    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let window = &record["windows"][0];
    assert_eq!(window["samples"], MAX_TRACKED_PCS as u64 + 25);
    assert_eq!(window["distinct_pcs"], MAX_TRACKED_PCS);
    assert_eq!(window["other_samples"], 25);
    Ok(())
}

#[test]
fn disabled_histogram_never_reads_the_guest_or_creates_a_file() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("pc.json");
    let mut histogram = PcHistogram::disabled();
    histogram.observe_at(Duration::ZERO, || Err("must not read".into()));
    histogram.finish()?;
    assert!(!path.exists());
    Ok(())
}
