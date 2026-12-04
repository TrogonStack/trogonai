use super::byte_budget_tests::{capacity, inline_bytes, scalar_channel};
use super::*;
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct ReleasePublication(PathBuf);

impl Drop for ReleasePublication {
    fn drop(&mut self) {
        std::fs::write(self.0.with_extension("release"), b"release")
            .expect("always release the private SDK publication gate");
    }
}

#[test]
#[ignore = "requires the private pinned Tokio diagnostic gate after the real FIFO claim"]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "the diagnostic gate path is an explicit opt-in supplied by the person running this ignored test"
    )
)]
fn private_pinned_sdk_fifo_hole_returns_shared_budget_with_live_senders() {
    let gate = PathBuf::from(
        std::env::var_os("TOKIO_MCP_DIAGNOSTIC_GATE")
            .expect("private pinned SDK diagnostic must be explicitly configured"),
    );
    assert!(!gate.with_extension("claimed").exists());
    assert!(!gate.with_extension("release").exists());
    let budget = EventByteBudget::new(capacity(16 * inline_bytes::<()>()));
    let (sink, stream) = scalar_channel(budget.clone(), 16);
    let producers = [sink.clone(), sink.clone()];
    std::thread::scope(|scope| {
        let producer = &producers[0];
        let first = std::thread::Builder::new()
            .name("mcp-fifo-hole-producer-a".into())
            .spawn_scoped(scope, move || producer.try_send(()))
            .expect("spawn paused publisher");
        let release = ReleasePublication(gate.clone());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !gate.with_extension("claimed").exists() {
            assert!(Instant::now() < deadline, "SETUP: FIFO claim gate not reached");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!first.is_finished(), "A must remain paused after FIFO claim");
        eprintln!("schedule: A claimed actual FIFO head and is paused");
        let second = scope.spawn(|| producers[1].try_send(()));
        assert_eq!(second.join().expect("B producer").expect("B send").get(), 1);
        eprintln!("schedule: B send and post-send check returned before receiver Drop");
        let (dropped, completion) = std::sync::mpsc::channel();
        let dropper = scope.spawn(move || {
            drop(stream);
            dropped.send(()).expect("report receiver Drop return");
        });
        completion
            .recv_timeout(Duration::from_secs(10))
            .expect("receiver Drop must return while A remains paused");
        dropper.join().expect("receiver dropper");
        assert!(!first.is_finished(), "Drop must not unblock or wait for A");
        eprintln!("schedule: receiver Drop returned while A remained paused");
        drop(release);
        assert_eq!(first.join().expect("A producer").expect("A send").get(), 0);
    });
    eprintln!("schedule: both producer calls joined; all sender handles still alive");
    assert!(sink.cancellation().is_cancelled());
    assert!(producers.iter().all(|p| p.cancellation().is_cancelled()));
    let (replacement, replacement_stream) = scalar_channel(budget.clone(), 16);
    for position in 0..16 {
        assert_eq!(
            replacement
                .try_send(())
                .expect("receiver Drop must return every credit for full shared-budget admission")
                .get(),
            position
        );
    }
    assert_eq!(budget.0.retained.load(Ordering::Acquire), 16 * inline_bytes::<()>());
    drop(replacement_stream);
    assert_eq!(budget.0.retained.load(Ordering::Acquire), 0);
    assert!(matches!(sink.try_send(()), Err(DeliveryError::Cancelled(()))));
    assert_eq!(sink.next_sequence.load(Ordering::Acquire), 2);
}
