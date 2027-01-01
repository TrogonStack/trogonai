use super::*;
use trogonai_harness_acp::hosted::{HostedPolicy, RecoveryAdvice};
use trogonai_harness_wasmtime_host::hosted::{HostedGuest, HostedPolicyComponent};

fn policy(budget: &str, recovery: &str) -> HostedPolicyComponent {
    let source = format!(
        r#"
(component
  (core module $module
    (memory (export "memory") 1)
    (func (export "budget") (param i64 i32) (result i32)
      (i32.store8 (i32.const 0) (i32.const 1))
      (i64.store (i32.const 8) ({budget}))
      i32.const 0)
    (func (export "recover") (param i32 i32) (result i32) {recovery}))
  (core instance $guest (instantiate $module))
  (type $advice (enum "stop" "retry-shorter"))
  (func $budget (param "available-tokens" u64) (param "removable-messages" u32) (result (option u64))
    (canon lift (core func $guest "budget") (memory (core memory $guest "memory"))))
  (func $recover (param "status" u16) (param "removable-messages" u32) (result $advice)
    (canon lift (core func $guest "recover")))
  (instance $policy
    (export "recovery-advice" (type $advice))
    (export "history-budget" (func $budget))
    (export "recover-overflow" (func $recover)))
  (export "trogonstack:trogonai/hosted-policy@0.1.0" (instance $policy)))
"#
    );
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), wat::parse_str(source).unwrap()).unwrap();
    HostedPolicyComponent::load(file.path()).unwrap()
}

#[test]
fn hosted_policy_rejects_excess_budget_invalid_discriminants_and_unbounded_execution() {
    let hostile = policy("i64.const -1", "i32.const 2");
    assert_eq!(hostile.history_budget(1024, 6), None);
    assert_eq!(hostile.recover_overflow(413, 6), RecoveryAdvice::Stop);
    let trapped = policy("unreachable", "(loop br 0) i32.const 1");
    assert_eq!(trapped.history_budget(1024, 6), None);
    assert_eq!(trapped.recover_overflow(413, 6), RecoveryAdvice::Stop);
    let valid = policy("local.get 0", "local.get 0 i32.const 413 i32.eq");
    assert_eq!(valid.history_budget(1024, 6), Some(1024));
    assert_eq!(valid.recover_overflow(413, 6), RecoveryAdvice::RetryShorter);
    assert_eq!(valid.recover_overflow(400, 6), RecoveryAdvice::Stop);
}

#[test]
fn hosted_policy_rejects_imports_and_guests_without_policy_support() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let bytes = wat::parse_str(r#"(component (import "capability" (func)))"#).unwrap();
    std::fs::write(file.path(), bytes).unwrap();
    assert!(HostedPolicyComponent::load(file.path()).is_err());
    std::fs::write(file.path(), wat::parse_str("(component)").unwrap()).unwrap();
    let guest = HostedGuest::from_path(file.path(), None).unwrap();
    assert!(guest.with_policy(policy("local.get 0", "i32.const 1")).is_err());
}

#[derive(Default)]
struct OverflowOnce(Mutex<Vec<Value>>);

#[async_trait]
impl HttpTransport for OverflowOnce {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let mut requests = self.0.lock().unwrap();
        requests.push(serde_json::from_slice(request.body.as_deref().unwrap()).unwrap());
        let (status, chunks) = if requests.len() == 1 {
            (413, vec![Ok(Bytes::from_static(b"request too large"))])
        } else {
            (200, says("Done."))
        };
        Ok(HttpResponse {
            status,
            headers: [("content-type".to_owned(), "text/event-stream".to_owned())].into(),
            body: Box::pin(futures_util::stream::iter(chunks)),
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(trogonai_skip_component_tests, ignore = "component tests are skipped")]
async fn hosted_policy_limits_real_guest_history_and_can_veto_only_the_opening_retry() {
    let path = support::required_component("trogonai-hosted-acp.wasm");
    let old = "obsolete ".repeat(2000);
    let options = json!({"version":1,"maxSteps":1,"autoFitContext":true,"exportHistory":true,
        "history":[{"role":"user","text":old},{"role":"assistant","text":"Obsolete."},
        {"role":"user","text":"Recent"},{"role":"assistant","text":"Fresh."},
        {"role":"user","text":"Pending"}]});
    for retry in [false, true] {
        let route = Arc::new(OverflowOnce::default());
        let model = model(route.clone()).unwrap();
        let advisor = policy("i64.const 512", if retry { "i32.const 1" } else { "i32.const 0" });
        let guest = HostedGuest::from_path(&path, None)
            .unwrap()
            .with_policy(advisor)
            .unwrap();
        let (mut client, input, output) = connect();
        let served = tokio::spawn(async move {
            guest
                .serve(REGISTRY.into(), model, input, output, HostedLimits::default(), None)
                .await
        });
        let mut approvals = 0;
        let ended = tokio::time::timeout(support::HANG_GUARD, async {
            let session = client.open_with(options.clone()).await;
            client
                .prompt(&session, |method, params| {
                    assert_eq!(method, "_libtrogonai/before_model_call");
                    approvals += 1;
                    assert_eq!(params["call"], approvals);
                    json!({"messages":[format!("Correction {approvals}")]})
                })
                .await
        })
        .await
        .unwrap();
        client.input = None;
        tokio::time::timeout(support::HANG_GUARD, served)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let sent = route.0.lock().unwrap();
        assert_eq!(approvals, 1 + usize::from(retry));
        assert_eq!(sent.len(), approvals);
        let first = sent[0].to_string();
        assert!(!first.contains("obsolete"));
        assert!(first.contains("Recent") && first.contains("Pending") && first.contains("Correction 1"));
        if retry {
            assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
            let metadata = &ended["result"]["_meta"]["libtrogonai"]["hosted"];
            assert_eq!(metadata["omittedHistoryMessages"], 4);
            assert_eq!(metadata["history"][0]["text"], old);
            let retry = sent[1].to_string();
            assert!(!retry.contains("Recent"));
            assert!(retry.contains("Pending") && retry.contains("Correction 1") && retry.contains("Correction 2"));
        } else {
            assert!(ended.get("error").is_some(), "{ended}");
        }
    }
}
