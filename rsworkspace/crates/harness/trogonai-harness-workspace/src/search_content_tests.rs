use std::future::{Future, poll_fn};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::{CancelToken, FileReadLimit, FileSystem, FsError, Metadata};
use trogonai_harness_types::FileIdentity;

use super::{SearchContentBudget, SearchContentError, SearchContentGap, SearchContentLimits};

enum Reply {
    Short,
    Failed,
    Oversized,
    Cancelled(CancelToken),
    Pending,
}

struct Probe {
    reply: Reply,
    reads: AtomicUsize,
}

impl Probe {
    fn new(reply: Reply) -> Self {
        Self {
            reply,
            reads: AtomicUsize::new(0),
        }
    }

    fn acquire(&self, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        match &self.reply {
            Reply::Short => Ok(b"abc".to_vec()),
            Reply::Failed => Err(FsError::Unsupported),
            Reply::Oversized => Ok(vec![b'x'; limit.get() + 1]),
            Reply::Cancelled(cancel) => {
                cancel.cancel();
                Ok(b"abc".to_vec())
            }
            Reply::Pending => unreachable!(),
        }
    }
}

#[async_trait]
impl FileSystem for Probe {
    async fn read(&self, _: &Path) -> Result<Vec<u8>, FsError> {
        panic!("bounded acquisition cannot fall back to a whole-file read");
    }

    async fn read_prefix_bounded(&self, _: &Path, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        if matches!(self.reply, Reply::Pending) {
            self.reads.fetch_add(1, Ordering::SeqCst);
            return std::future::pending().await;
        }
        self.acquire(limit)
    }

    async fn read_range_bounded(&self, _: &Path, _: u64, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.acquire(limit)
    }

    async fn write(&self, _: &Path, _: &[u8]) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn metadata(&self, _: &Path) -> Result<Metadata, FsError> {
        Err(FsError::Unsupported)
    }

    async fn read_dir(&self, _: &Path) -> Result<Vec<PathBuf>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn remove(&self, _: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn remove_dir(&self, _: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn read_link(&self, _: &Path) -> Result<Option<PathBuf>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn entry_identity(&self, _: &Path) -> Result<FileIdentity, FsError> {
        Err(FsError::Unsupported)
    }

    async fn create_dir_all(&self, _: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn rename(&self, _: &Path, _: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn canonicalize(&self, _: &Path) -> Result<PathBuf, FsError> {
        Err(FsError::Unsupported)
    }
}

fn budget() -> SearchContentBudget {
    SearchContentBudget::new(SearchContentLimits::new(
        NonZeroUsize::new(10).unwrap(),
        NonZeroUsize::new(16).unwrap(),
    ))
}

#[test]
fn a_successful_short_reply_refunds_only_unused_bytes_for_both_read_shapes() {
    let probe = Probe::new(Reply::Short);
    let mut budget = budget();
    let cancel = CancelToken::new();
    let prefix = block_on(budget.read_prefix(&probe, Path::new("/f"), FileReadLimit::new(8), &cancel));
    assert_eq!(prefix.unwrap(), b"abc");
    assert_eq!(budget.used(), 3);
    let range = block_on(budget.read_range(&probe, Path::new("/f"), 3, FileReadLimit::new(8), &cancel));
    assert_eq!(range.unwrap(), b"abc");
    assert_eq!(budget.used(), 6);
    assert_eq!(probe.reads.load(Ordering::SeqCst), 2);
}

#[test]
fn a_failed_acquisition_keeps_its_reservation_and_cannot_renew_the_allowance() {
    let probe = Probe::new(Reply::Failed);
    let mut budget = budget();
    let cancel = CancelToken::new();
    assert!(matches!(
        block_on(budget.read_prefix(&probe, Path::new("/f"), FileReadLimit::new(8), &cancel)),
        Err(SearchContentError::Host(FsError::Unsupported))
    ));
    assert_eq!(budget.used(), 8);
    assert!(matches!(
        block_on(budget.read_range(&probe, Path::new("/f"), 0, FileReadLimit::new(9), &cancel)),
        Err(SearchContentError::Limit(SearchContentGap::AcquisitionBudget))
    ));
    assert_eq!(budget.used(), 8);
    assert_eq!(probe.reads.load(Ordering::SeqCst), 1);
}

#[test]
fn a_reply_exceeding_the_host_contract_is_refused_without_refunding() {
    let probe = Probe::new(Reply::Oversized);
    let mut budget = budget();
    assert!(matches!(
        block_on(budget.read_range(&probe, Path::new("/f"), 0, FileReadLimit::new(8), &CancelToken::new(),)),
        Err(SearchContentError::Limit(SearchContentGap::HostReplyLimit))
    ));
    assert_eq!(budget.used(), 8);
}

#[test]
fn cancellation_during_a_short_reply_keeps_the_full_reservation() {
    let cancel = CancelToken::new();
    let probe = Probe::new(Reply::Cancelled(cancel.clone()));
    let mut budget = budget();
    assert!(matches!(
        block_on(budget.read_prefix(&probe, Path::new("/f"), FileReadLimit::new(8), &cancel)),
        Err(SearchContentError::Cancelled)
    ));
    assert_eq!(budget.used(), 8);
}

#[test]
fn cancellation_before_reservation_neither_acquires_nor_charges_content() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let probe = Probe::new(Reply::Short);
    let mut budget = budget();
    assert!(matches!(
        block_on(budget.read_prefix(&probe, Path::new("/f"), FileReadLimit::new(8), &cancel)),
        Err(SearchContentError::Cancelled)
    ));
    assert_eq!(budget.used(), 0);
    assert_eq!(probe.reads.load(Ordering::SeqCst), 0);
}

#[test]
fn a_pending_acquisition_is_cancelled_without_refunding_its_live_reservation() {
    let cancel = CancelToken::new();
    let probe = Probe::new(Reply::Pending);
    let mut budget = budget();
    let result = block_on(async {
        let mut request = std::pin::pin!(budget.read_prefix(&probe, Path::new("/f"), FileReadLimit::new(8), &cancel,));
        poll_fn(|task| match request.as_mut().poll(task) {
            Poll::Pending if !cancel.is_cancelled() => {
                assert_eq!(probe.reads.load(Ordering::SeqCst), 1);
                cancel.cancel();
                task.waker().wake_by_ref();
                Poll::Pending
            }
            result => result,
        })
        .await
    });
    assert!(matches!(result, Err(SearchContentError::Cancelled)));
    assert_eq!(budget.used(), 8);
    assert_eq!(probe.reads.load(Ordering::SeqCst), 1);
}
