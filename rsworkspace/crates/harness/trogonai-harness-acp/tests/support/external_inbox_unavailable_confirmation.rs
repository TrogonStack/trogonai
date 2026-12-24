//! A store that could not decide a registration step is asked again, not obeyed.

use super::*;
use std::pin::Pin;
use trogonai_harness_host::handoff::{ClaimAccess, HandoffError, RecoveryTarget, Settlement};
use trogonai_harness_host::journal::{JournalCursor, JournalLoad, JournalStoreError};
use trogonai_harness_host::scope_lifecycle::ScopeStatus;

/// Answers `Unavailable` a set number of times at one step, as a durable store
/// does when its lock wait runs out under load. An undecided append is stored
/// first, so only its acknowledgement is lost.
pub(super) struct UndecidedStore {
    memory: Arc<MemoryJournalStore>,
    /// Another writer that gets in between a claimed writer's read and its next append.
    rival: Mutex<Option<Rival>>,
    step: Step,
    undecided: AtomicUsize,
    asked: AtomicUsize,
}

type Rival = Pin<Box<dyn Future<Output = ()> + Send>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Confirm,
    Load,
    Append,
}

impl UndecidedStore {
    /// Decides everything, but lets `rival` finish before the next claimed append lands.
    pub(super) fn overtaken(memory: Arc<MemoryJournalStore>, rival: Rival) -> Arc<Self> {
        Arc::new(Self {
            memory,
            rival: Mutex::new(Some(rival)),
            step: Step::Append,
            undecided: AtomicUsize::new(0),
            asked: AtomicUsize::new(0),
        })
    }

    /// Counts one request at `step` and reports whether it stays undecided.
    fn undecided_at(&self, step: Step) -> bool {
        if step != self.step {
            return false;
        }
        self.asked.fetch_add(1, Ordering::SeqCst);
        let undecided = self.undecided.load(Ordering::SeqCst);
        if undecided == 0 {
            return false;
        }
        self.undecided.store(undecided - 1, Ordering::SeqCst);
        true
    }
}

#[async_trait::async_trait]
impl JournalStore for UndecidedStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.memory.load(id, bounds).await
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.memory.append(id, expected, event).await
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.memory.checkpoint(id, expected, snapshot).await
    }
}

#[async_trait::async_trait]
impl HandoffStore for UndecidedStore {
    async fn scope_status(&self, journal: &JournalId) -> Result<ScopeStatus, HandoffError> {
        self.memory.scope_status(journal).await
    }

    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.memory.claim(request).await
    }

    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.memory.claim_terminal(request).await
    }

    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.memory.start(claim).await
    }

    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.memory.check(claim)
    }

    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.memory.check_journal(claim)
    }

    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        if self.undecided_at(Step::Confirm) {
            return Err(JournalStoreError::Unavailable.into());
        }
        self.memory.confirm_claim(claim, access).await
    }

    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        if self.undecided_at(Step::Load) {
            return Err(JournalStoreError::Unavailable.into());
        }
        self.memory.load_claimed(claim, access, bounds).await
    }

    async fn revoked(&self, claim: &WorkerClaim) {
        self.memory.revoked(claim).await;
    }

    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.memory.recovery_target(claim, proposed).await
    }

    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.memory.bound_recovery_target(claim).await
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        self.memory.settle(claim, outcome).await
    }

    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.memory.settlement(claim).await
    }

    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        let rival = self.rival.lock().expect("rival").take();
        if let Some(rival) = rival {
            rival.await;
        }
        let cursor = self.memory.append_claimed(claim, expected, event).await?;
        if self.undecided_at(Step::Append) {
            return Err(JournalStoreError::Unavailable);
        }
        Ok(cursor)
    }

    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.memory.checkpoint_claimed(claim, expected, snapshot).await
    }
}

async fn undecided(step: Step, times: usize) -> (Arc<UndecidedStore>, WorkerClaim) {
    let (memory, owner) = seeded().await;
    let store = Arc::new(UndecidedStore {
        memory,
        rival: Mutex::new(None),
        step,
        undecided: AtomicUsize::new(times),
        asked: AtomicUsize::new(0),
    });
    (store, owner)
}

fn registrations_in(store: &UndecidedStore) -> usize {
    block_on(Journal::open(store.memory.clone(), journal_id()))
        .expect("read journal")
        .state()
        .external_operations()
        .iter()
        .filter(|registered| registered.registration() == &operation())
        .count()
}

fn register_once_undecided(step: Step, asked: usize) {
    let (store, owner) = block_on(undecided(step, 1));
    let inbox = ExternalInbox::new(store.clone(), journal_id(), producer());

    block_on(inbox.register(&owner, operation()))
        .expect("one undecided answer must not fail a registration the claim still owns");

    assert_eq!(store.asked.load(Ordering::SeqCst), asked);
    assert_eq!(registrations_in(&store), 1, "the operation is registered exactly once");
}

#[test]
fn registration_asks_again_when_the_store_cannot_decide_the_claim_once() {
    register_once_undecided(Step::Confirm, 2);
}

#[test]
fn registration_asks_again_when_the_store_cannot_load_the_journal_once() {
    register_once_undecided(Step::Load, 2);
}

#[test]
fn registration_finds_its_own_unacknowledged_append_instead_of_failing() {
    // The retry finds the stored operation, so it never appends again.
    register_once_undecided(Step::Append, 1);
}

#[test]
fn registration_gives_up_when_the_store_never_decides_the_claim() {
    let (store, owner) = block_on(undecided(Step::Confirm, usize::MAX));
    let inbox = ExternalInbox::new(store.clone(), journal_id(), producer());

    assert!(matches!(
        block_on(inbox.register(&owner, operation())),
        Err(ExternalWorkError::Authority(HandoffError::Storage(
            JournalStoreError::Unavailable
        )))
    ));
    assert_eq!(
        store.asked.load(Ordering::SeqCst),
        3,
        "the store is asked a bounded number of times before the inbox gives up"
    );
    assert_eq!(
        registrations_in(&store),
        0,
        "nothing is registered without a decided claim"
    );
}
