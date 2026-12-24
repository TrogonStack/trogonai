use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_types::GenerationRecord;
use trogonai_harness_usage::local::{LedgerUnavailable, LocalRecord};

use super::*;

#[derive(Default)]
struct Recording {
    completions: Mutex<Vec<Completion>>,
    broken: bool,
}

#[async_trait(?Send)]
impl Ledger for Recording {
    async fn record(
        &self,
        _sign_in: &LocalSignIn,
        completion: &Completion,
        _cancel: &CancelToken,
    ) -> Result<(), LedgerUnavailable> {
        if self.broken {
            return Err(LedgerUnavailable::because("the disk is full"));
        }
        self.completions.lock().unwrap().push(completion.clone());
        Ok(())
    }

    async fn read(&self, _sign_in: &LocalSignIn, _cancel: &CancelToken) -> Result<LocalRecord, LedgerUnavailable> {
        Ok(LocalRecord {
            since: None,
            completions: Vec::<GenerationRecord>::new(),
        })
    }
}

fn local(ledger: &Arc<Recording>, tracer: &Arc<Tracer>) -> Option<LocalUsage> {
    let ledger = Arc::clone(ledger) as Arc<dyn Ledger>;
    LocalUsage::of(
        Some(&ledger),
        Some(CredentialSource::Configured),
        ProviderId::Gateway,
        "acme/model-1",
        tracer,
        &CancelToken::new(),
    )
}

#[test]
fn each_answer_is_recorded_with_its_reasoning() {
    let ledger = Arc::new(Recording::default());
    let usage = local(&ledger, &Arc::new(Tracer::disabled())).expect("a local sign-in");

    block_on(usage.report_reasoning_usage(
        ReportedUsage {
            input: Some(9),
            output: Some(4),
        },
        Some(1),
    ));

    let completions = ledger.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].model().as_str(), "acme/model-1");
    assert_eq!(completions[0].tokens().reasoning(), Some(1));
}

#[test]
fn a_provider_with_usage_reports_has_nothing_to_record() {
    let ledger = Arc::new(Recording::default()) as Arc<dyn Ledger>;
    let tracer = Arc::new(Tracer::disabled());
    let cancel = CancelToken::new();
    for source in [
        CredentialSource::TrogonaiLogin,
        CredentialSource::StoredKey,
        CredentialSource::AiGatewayApiKey,
        CredentialSource::ChatgptSubscription,
        CredentialSource::GrokSubscription,
    ] {
        let usage = LocalUsage::of(
            Some(&ledger),
            Some(source),
            ProviderId::Gateway,
            "acme/model-1",
            &tracer,
            &cancel,
        );
        assert!(usage.is_none(), "{source:?}");
    }
}

#[test]
fn a_failed_record_leaves_a_trace_with_the_reason() {
    let ledger = Arc::new(Recording {
        broken: true,
        ..Recording::default()
    });
    let sink = Arc::new(trogonai_harness_host::trace::CapturingTraceSink::new());
    let tracer = Arc::new(Tracer::disabled().with_sink(sink.clone()));
    let usage = local(&ledger, &tracer).expect("a local sign-in");

    block_on(usage.report_usage(ReportedUsage {
        input: Some(1),
        output: Some(1),
    }));

    let lines = sink.written();
    assert!(lines.contains("event=record_failed"), "{lines}");
    assert!(lines.contains("the disk is full"), "{lines}");
}
