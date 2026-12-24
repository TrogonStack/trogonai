use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, SequentialEntropy};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::ModelId;
use trogonai_harness_types::ProviderId;
use trogonai_harness_types::config::CredentialSource;

use super::*;

const NOW_MS: u64 = 20_737 * 86_400_000 + 3_600_000;

fn ledger() -> (Arc<MemoryPrivateDir>, SignInLedger) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(NOW_MS));
    let timer = FixedTimer::on(clock.clone());
    let ledger = SignInLedger::new(
        PrivateStore::new(Arc::clone(&dir) as Arc<dyn trogonai_harness_host::PrivateDirHandle>),
        Arc::new(clock),
        Arc::new(timer),
        Arc::new(SequentialEntropy::new()),
    );
    (dir, ledger)
}

fn sign_in(source: CredentialSource) -> LocalSignIn {
    LocalSignIn::of(source, ProviderId::Gateway).expect("a provider without usage reports")
}

fn completion(input: u64, output: u64) -> Completion {
    let model = ModelId::new("acme/model-1").expect("a model id");
    Completion::new(model, Some(input), Some(output), Some(2)).expect("a completion")
}

#[test]
fn a_recorded_completion_reads_back() {
    let (_dir, ledger) = ledger();
    let sign_in = sign_in(CredentialSource::Configured);

    block_on(ledger.record(&sign_in, &completion(100, 20), &CancelToken::new())).expect("recorded");
    block_on(ledger.record(&sign_in, &completion(5, 5), &CancelToken::new())).expect("recorded");
    let read = block_on(ledger.read(&sign_in, &CancelToken::new())).expect("read");
    let records = read.completions;

    assert_eq!(
        read.since.map(UnixMillis::as_millis),
        Some(i64::try_from(NOW_MS).expect("in range"))
    );
    assert_eq!(records.len(), 2);
    assert_ne!(records[0].id, records[1].id);
    assert_eq!(records[0].model.as_str(), "acme/model-1");
    assert_eq!(records[0].tokens.prompt(), 100);
    assert_eq!(records[0].tokens.output(), 20);
    assert_eq!(records[0].tokens.reasoning(), Some(2));
    assert_eq!(
        records[0].created_at.as_millis(),
        i64::try_from(NOW_MS).expect("in range")
    );
}

#[test]
fn a_charge_the_provider_reported_is_recorded_as_the_completions_cost() {
    let (_dir, ledger) = ledger();
    let sign_in = sign_in(CredentialSource::Configured);
    let cancel = CancelToken::new();

    block_on(ledger.record(&sign_in, &completion(10, 2).charged(Some(4_120)), &cancel)).expect("recorded");
    block_on(ledger.record(&sign_in, &completion(10, 2), &cancel)).expect("recorded");
    let records = block_on(ledger.read(&sign_in, &cancel)).expect("read").completions;

    assert!((records[0].cost.amount() - 0.00412).abs() < 1e-12);
    // Nothing reported is nothing billed that trogonai knows of.
    assert!(records[1].cost.amount().abs() < f64::EPSILON);
}

#[test]
fn a_sign_in_that_never_recorded_reads_empty_without_creating_anything() {
    let (dir, ledger) = ledger();

    let read = block_on(ledger.read(&sign_in(CredentialSource::HostManaged), &CancelToken::new())).expect("read");

    assert_eq!(read, LocalRecord::default());
    assert!(dir.dir(".trogonai-agent").is_none());
}

#[test]
fn each_sign_in_reads_only_its_own_completions() {
    let (_dir, ledger) = ledger();
    let configured = sign_in(CredentialSource::Configured);
    let oidc = sign_in(CredentialSource::VercelOidcToken);

    let cancel = CancelToken::new();
    block_on(ledger.record(&configured, &completion(1, 3), &cancel)).expect("recorded");

    let read = |sign_in| block_on(ledger.read(sign_in, &cancel)).expect("read");
    assert_eq!(read(&configured).completions.len(), 1);
    assert!(read(&oidc).completions.is_empty());
}

#[test]
fn a_record_another_process_adds_to_is_seen_by_a_ledger_that_already_read_it() {
    let (dir, ledger) = ledger();
    let other = SignInLedger::new(
        PrivateStore::new(Arc::clone(&dir) as Arc<dyn trogonai_harness_host::PrivateDirHandle>),
        Arc::clone(&ledger.clock),
        Arc::clone(&ledger.timer),
        Arc::new(SequentialEntropy::new()),
    );
    let sign_in = sign_in(CredentialSource::Configured);
    let cancel = CancelToken::new();

    block_on(ledger.record(&sign_in, &completion(1, 1), &cancel)).expect("recorded");
    assert_eq!(
        block_on(ledger.read(&sign_in, &cancel))
            .expect("read")
            .completions
            .len(),
        1
    );
    block_on(other.record(&sign_in, &completion(2, 2), &cancel)).expect("recorded");
    block_on(ledger.record(&sign_in, &completion(3, 3), &cancel)).expect("recorded");

    let read = block_on(ledger.read(&sign_in, &cancel)).expect("read");
    let inputs: Vec<_> = read.completions.iter().map(|record| record.tokens.prompt()).collect();
    assert_eq!(inputs, [1, 2, 3]);
}
