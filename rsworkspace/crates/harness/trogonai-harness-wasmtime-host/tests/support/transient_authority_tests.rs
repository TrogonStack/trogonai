//! Transient-authority claim contention regressions for the durable lifecycle.

use super::durable_claim_contention::Probe;
use super::*;
use std::future::Future;
use std::task::Poll;

async fn poll_once<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
    std::future::poll_fn(|context| Poll::Ready(future.as_mut().poll(context))).await
}
use trogonai_harness_host::private_state::{LeafName, PrivateFileLock};

fn observed_store(path: &Path, probe: Arc<Probe>) -> StoreFixture {
    StoreFixture::new(PrivateStore::new(super::durable_claim_contention::wrap(
        open_private_dir(path).unwrap(),
        probe,
    )))
}

async fn hold_actual_owner_lock(path: &Path) -> PrivateFileLock {
    let root = PrivateStore::new(open_private_dir(path).unwrap());
    let leaf = LeafName::new(format!(
        "journal-{}.lock",
        ContentHash::of(journal_id().as_str().as_bytes())
    ))
    .unwrap();
    root.lock(
        &leaf,
        Duration::ZERO,
        &SystemClock::new(),
        &BlockingTimer,
        &CancelToken::new(),
    )
    .await
    .expect("independent native handle owns the actual journal lock")
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test(flavor = "current_thread")]
async fn durable_reopen_waits_for_real_contention_while_a_same_executor_sibling_advances() {
    let directory = Directory::new();
    let probe = Arc::new(Probe::new());
    let storage = observed_store(&directory.0, probe.clone());
    let first = claim(storage.as_ref(), None, "unused-owner").await;
    let stores = trogonai_harness_wasmtime_host::HostStores::in_memory();
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
    let mut original = Harness::with_shared_stores(None, stores.clone(), scope.clone()).await;
    let (session, id) = original.open().await;
    session.resource_drop_async(&mut original.store).await.unwrap();
    drop(original);
    let before = stores
        .sessions
        .session_load(&scope, id.as_str().to_owned())
        .await
        .unwrap()
        .unwrap();
    let fresh_scope = scope.new_session();
    let mut fresh = Harness::with_shared_stores(None, stores.clone(), fresh_scope.clone()).await;
    fresh.grant(storage.clone(), id.clone(), first.clone());
    let mut held = Some(hold_actual_owner_lock(&directory.0).await);
    let baseline = probe.contentions();
    let ticks = AtomicUsize::new(0);
    let lifecycle = fresh.instance.trogonstack_trogonai_durable_worker_v1();
    probe.marker(format_args!(
        "measured public reopen starts after JIT, canonical setup and real lock acquisition"
    ));
    let restored = tokio::time::timeout(Duration::from_secs(2), fresh.store.run_concurrent(async |accessor| {
            let mut reopen = Box::pin(lifecycle.call_reopen(accessor, id.as_str().to_owned(), Some(OPEN.to_vec())));
            let drive = async {
                loop {
                    match poll_once(reopen.as_mut()).await {
                        Poll::Ready(result) => {
                            probe.dump().unwrap();
                            assert!(probe.contentions() > baseline, "setup must reach a real native try_lock(false) before this semantic assertion");
                            panic!("transient real-lock contention must retain the public guest reopen future; got {result:?}");
                        }
                        Poll::Pending => {}
                    }
                    if probe.contentions() > baseline { break; }
                    tokio::task::yield_now().await;
                }
                while ticks.load(Ordering::SeqCst) == 0 {
                    assert!(poll_once(reopen.as_mut()).await.is_pending(), "uncertain authority cannot resolve the guest call before lock release");
                    tokio::task::yield_now().await;
                }
                assert!(held.is_some(), "same-executor progress precedes real lock release");
                assert!(poll_once(reopen.as_mut()).await.is_pending());
                assert!(fresh.activity.requests.lock().unwrap().is_empty());
                assert!(fresh.activity.calls.lock().unwrap().is_empty());
                probe.marker(format_args!("sibling advanced before releasing actual native owner lock"));
                drop(held.take());
                reopen.await.unwrap().expect("current canonical grant becomes confirmed after actual lock release")
            };
            let sibling = async {
                while probe.contentions() == baseline { tokio::task::yield_now().await; }
                tokio::task::yield_now().await;
                ticks.fetch_add(1, Ordering::SeqCst);
            };
            let (restored, ()) = tokio::join!(drive, sibling);
            restored
        })).await.expect("guest contention stays within the existing finite native wait budget").unwrap();
    probe.dump().unwrap();
    assert_eq!(ticks.load(Ordering::SeqCst), 1);
    storage
        .check(&first)
        .expect("transient contention does not revoke the current claim");
    let agent = fresh.instance.trogonstack_trogonai_agent();
    let restored_id = fresh
        .store
        .run_concurrent(async |accessor| agent.session().call_id(accessor, restored.session).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored_id, id.as_str());
    let after = stores
        .sessions
        .session_load(&fresh_scope, id.as_str().to_owned())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.value, before.value);
    assert_eq!(after.revision, before.revision);
    let ids = stores
        .sessions
        .session_list(&fresh_scope)
        .await
        .unwrap()
        .into_iter()
        .map(|value| value.id)
        .collect::<Vec<_>>();
    assert_eq!(ids, vec![id.as_str().to_owned()]);
    assert!(fresh.activity.requests.lock().unwrap().is_empty());
    assert!(fresh.activity.calls.lock().unwrap().is_empty());
    restored.worker.resource_drop_async(&mut fresh.store).await.unwrap();
    restored.session.resource_drop_async(&mut fresh.store).await.unwrap();
}
