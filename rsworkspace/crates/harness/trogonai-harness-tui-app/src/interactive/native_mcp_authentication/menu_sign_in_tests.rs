//! Tests for MCP menu sign-in.

use super::*;
use std::sync::atomic::AtomicUsize;

struct FailedOpener(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl UrlOpener for FailedOpener {
    async fn launch(&self, _target: &str) -> LaunchOutcome {
        self.0.fetch_add(1, Ordering::Relaxed);
        LaunchOutcome::NotLaunched
    }
}

#[test]
fn menu_url_snapshot_does_not_consume_the_once_delivered_transcript_announcement() {
    let (announcements, received) = mpsc::sync_channel(ANNOUNCEMENT_CHANNEL_CAPACITY);
    let latest_url = Arc::new(Mutex::new(None));
    let launches = Arc::new(AtomicUsize::new(0));
    let cancel = CancelToken::new();
    let opener = AnnouncingOpener {
        inner: Arc::new(FailedOpener(Arc::clone(&launches))),
        announcements,
        latest_url: Arc::clone(&latest_url),
        cancel: cancel.clone(),
    };
    let target = "https://issuer.test/authorize?state=original%20bytes";
    assert!(matches!(
        futures_executor::block_on(opener.launch(target)),
        LaunchOutcome::NotLaunched
    ));
    for _ in 0..2 {
        assert_eq!(latest_url.lock().unwrap().as_deref(), Some(target));
    }
    assert_eq!(received.try_iter().collect::<Vec<_>>(), vec![target.to_owned()]);
    assert!(received.try_iter().next().is_none());
    cancel.cancel();
    futures_executor::block_on(opener.launch("https://issuer.test/obsolete"));
    assert_eq!(latest_url.lock().unwrap().as_deref(), Some(target));
    assert_eq!(launches.load(Ordering::Relaxed), 1);
}
