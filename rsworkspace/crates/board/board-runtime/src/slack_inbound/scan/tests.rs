use std::time::Duration;

use futures_util::{StreamExt, stream};

use super::{ScanEntry, collect};

const IDLE: Duration = Duration::from_millis(50);

fn entry(sequence: u64, pending: u64) -> anyhow::Result<ScanEntry> {
    Ok(ScanEntry {
        subject: format!("subject.{sequence}"),
        sequence,
        pending,
    })
}

fn sequences(entries: &[ScanEntry]) -> Vec<u64> {
    entries.iter().map(|entry| entry.sequence).collect()
}

#[tokio::test]
async fn a_stream_that_stalls_after_a_purge_ends_the_scan() -> anyhow::Result<()> {
    // The pending count said three, but two events were purged before delivery.
    let events = stream::iter([entry(1, 2)]).chain(stream::pending());

    let seen = tokio::time::timeout(Duration::from_secs(5), collect(events, 3, IDLE)).await??;

    assert_eq!(sequences(&seen), [1]);
    Ok(())
}

#[tokio::test]
async fn a_stream_that_ends_early_ends_the_scan() -> anyhow::Result<()> {
    let seen = collect(stream::iter([entry(1, 4)]), 5, IDLE).await?;

    assert_eq!(sequences(&seen), [1]);
    Ok(())
}

#[tokio::test]
async fn nothing_pending_ends_the_scan_without_waiting() -> anyhow::Result<()> {
    let events = stream::iter([entry(1, 1), entry(2, 0)]).chain(stream::pending());

    let seen = tokio::time::timeout(Duration::from_secs(5), collect(events, 10, Duration::from_secs(60))).await??;

    assert_eq!(sequences(&seen), [1, 2]);
    Ok(())
}

#[tokio::test]
async fn the_scan_reads_at_most_the_limit() -> anyhow::Result<()> {
    let events = stream::iter([entry(1, 3), entry(2, 2), entry(3, 1), entry(4, 0)]);

    let seen = collect(events, 2, IDLE).await?;

    assert_eq!(sequences(&seen), [1, 2]);
    Ok(())
}
