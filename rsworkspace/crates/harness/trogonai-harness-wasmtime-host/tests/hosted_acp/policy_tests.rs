use super::*;
use trogonai_harness_acp::hosted::{
    ExchangeInfo, FitDecision, FitInput, FitPlan, HostedPolicy, OverflowDecision, OverflowInput, PolicyCapabilities,
    RecoveryAdvice, SummaryAction,
};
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

fn context_policy(data: &str, fit_body: &str, overflow_body: &str) -> HostedPolicyComponent {
    let source = format!(
        r#"
(component
  (core module $module
    (memory (export "memory") 1)
    (global $heap (mut i32) (i32.const 4096))
    {data}
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (local $ptr i32)
      (local.set $ptr
        (i32.and
          (i32.add (global.get $heap) (i32.sub (local.get 2) (i32.const 1)))
          (i32.xor (i32.sub (local.get 2) (i32.const 1)) (i32.const -1))))
      (global.set $heap (i32.add (local.get $ptr) (local.get 3)))
      (local.get $ptr))
    (func (export "plan-fit")
      (param i64 i32 i64 i32 i32 i32 i32 i32) (result i32)
      {fit_body})
    (func (export "plan-overflow")
      (param i32 i32 i64 i32 i32 i32 i32 i32) (result i32)
      {overflow_body}))
  (core instance $guest (instantiate $module))
  (type $exchange-info (record
    (field "id" u32)
    (field "message-count" u32)
    (field "estimated-tokens" u64)
    (field "tool-pairs" u32)
    (field "has-tool-error" bool)
    (field "has-images" bool)
    (field "tool-names" (list string))
    (field "user-excerpt" (option string))
    (field "assistant-excerpt" (option string))))
  (type $fit-input (record
    (field "available-tokens" u64)
    (field "max-summary-bytes" u32)
    (field "max-summary-tokens" u64)
    (field "exchanges" (list $exchange-info))
    (field "already-omitted-exchanges" u32)
    (field "already-omitted-messages" u32)
    (field "has-active-summary" bool)))
  (type $summary-action (variant
    (case "none")
    (case "keep-existing")
    (case "replace" string)))
  (type $fit-plan (record
    (field "keep-exchanges" (list u32))
    (field "summary" $summary-action)))
  (type $fit-decision (variant
    (case "builtin")
    (case "refuse")
    (case "budget" u64)
    (case "plan" $fit-plan)))
  (type $overflow-input (record
    (field "status" u16)
    (field "max-summary-bytes" u32)
    (field "max-summary-tokens" u64)
    (field "exchanges" (list $exchange-info))
    (field "already-omitted-exchanges" u32)
    (field "already-omitted-messages" u32)
    (field "has-active-summary" bool)))
  (type $overflow-decision (variant
    (case "builtin")
    (case "stop")
    (case "drop-all" $summary-action)
    (case "retry-plan" $fit-plan)))
  (func $plan-fit (param "input" $fit-input) (result $fit-decision)
    (canon lift (core func $guest "plan-fit")
      (memory (core memory $guest "memory"))
      (realloc (core func $guest "cabi_realloc"))))
  (func $plan-overflow (param "input" $overflow-input) (result $overflow-decision)
    (canon lift (core func $guest "plan-overflow")
      (memory (core memory $guest "memory"))
      (realloc (core func $guest "cabi_realloc"))))
  (instance $policy
    (export "exchange-info" (type $exchange-info))
    (export "fit-input" (type $fit-input))
    (export "summary-action" (type $summary-action))
    (export "fit-plan" (type $fit-plan))
    (export "fit-decision" (type $fit-decision))
    (export "overflow-input" (type $overflow-input))
    (export "overflow-decision" (type $overflow-decision))
    (export "plan-fit" (func $plan-fit))
    (export "plan-overflow" (func $plan-overflow)))
  (export "trogonstack:trogonai/hosted-context-policy@0.1.0" (instance $policy)))
"#
    );
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), wat::parse_str(source).unwrap()).unwrap();
    HostedPolicyComponent::load(file.path()).unwrap()
}

fn sample_exchange(id: u32, user_excerpt: Option<&str>) -> ExchangeInfo {
    ExchangeInfo {
        id,
        message_count: 2,
        estimated_tokens: 100,
        tool_pairs: 0,
        has_tool_error: false,
        has_images: false,
        tool_names: vec!["lookup".to_owned()],
        user_excerpt: user_excerpt.map(str::to_owned),
        assistant_excerpt: None,
    }
}

#[test]
fn hosted_context_policy_selects_exchanges_bounds_summaries_and_fails_closed() {
    let data = r#"
      (data (i32.const 256) "\00\00\00\00\02\00\00\00")
      (data (i32.const 300) "Dropped middle.")
      (data (i32.const 350) "Overflow compacted.")
    "#;
    let fit = r#"
      (i32.store8 (i32.const 0) (i32.const 3))
      (i32.store (i32.const 8) (i32.const 256))
      (i32.store (i32.const 12) (i32.const 2))
      (i32.store8 (i32.const 16) (i32.const 2))
      (i32.store (i32.const 20) (i32.const 300))
      (i32.store (i32.const 24) (i32.const 15))
      (i32.const 0)
    "#;
    let overflow = r#"
      (i32.store8 (i32.const 64) (i32.const 3))
      (i32.store (i32.const 68) (i32.const 260))
      (i32.store (i32.const 72) (i32.const 1))
      (i32.store8 (i32.const 76) (i32.const 2))
      (i32.store (i32.const 80) (i32.const 350))
      (i32.store (i32.const 84) (i32.const 19))
      (i32.const 64)
    "#;
    let valid = context_policy(data, fit, overflow);
    assert!(valid.is_context_policy());
    assert_eq!(
        valid.capabilities(),
        PolicyCapabilities {
            structured_context: true,
            excerpts: false,
        }
    );
    let fit_input = FitInput {
        available_tokens: 1024,
        max_summary_bytes: 4096,
        max_summary_tokens: 512,
        exchanges: vec![
            sample_exchange(0, None),
            sample_exchange(1, None),
            sample_exchange(2, None),
        ],
        already_omitted_exchanges: 0,
        already_omitted_messages: 0,
        has_active_summary: false,
    };
    assert_eq!(
        valid.plan_fit(&fit_input),
        Some(FitDecision::Plan(FitPlan {
            keep_exchanges: vec![0, 2],
            summary: SummaryAction::Replace("Dropped middle.".to_owned()),
        }))
    );
    let overflow_input = OverflowInput {
        status: 413,
        max_summary_bytes: 4096,
        max_summary_tokens: 256,
        exchanges: vec![sample_exchange(0, None), sample_exchange(2, None)],
        already_omitted_exchanges: 1,
        already_omitted_messages: 2,
        has_active_summary: true,
    };
    assert_eq!(
        valid.plan_overflow(&overflow_input),
        Some(OverflowDecision::RetryPlan(FitPlan {
            keep_exchanges: vec![2],
            summary: SummaryAction::Replace("Overflow compacted.".to_owned()),
        }))
    );

    let hostile = context_policy(
        "",
        "(i32.store8 (i32.const 0) (i32.const 2)) (i64.store (i32.const 8) (i64.const -1)) (i32.const 0)",
        "(i32.store8 (i32.const 64) (i32.const 9)) (i32.const 64)",
    );
    assert_eq!(hostile.plan_fit(&fit_input), Some(FitDecision::Refuse));
    assert_eq!(hostile.plan_overflow(&overflow_input), Some(OverflowDecision::Stop));

    let trapped = context_policy("", "unreachable", "(loop br 0) (i32.const 64)");
    assert_eq!(trapped.plan_fit(&fit_input), Some(FitDecision::Refuse));
    assert_eq!(trapped.plan_overflow(&overflow_input), Some(OverflowDecision::Stop));
}

#[test]
fn hosted_context_policy_strips_excerpts_unless_opted_in() {
    // Inspects exchanges[0].user_excerpt option tag at offset 32: returns Budget(1) if Some, Budget(0) if None.
    let inspect_excerpt = r#"
      (i32.store8 (i32.const 0) (i32.const 2))
      (i64.store (i32.const 8)
        (i64.extend_i32_u (i32.load8_u (i32.add (local.get 3) (i32.const 32)))))
      (i32.const 0)
    "#;
    let stop = "(i32.store8 (i32.const 64) (i32.const 1)) (i32.const 64)";
    let fit_input = FitInput {
        available_tokens: 1024,
        max_summary_bytes: 4096,
        max_summary_tokens: 512,
        exchanges: vec![sample_exchange(0, Some("sensitive user prompt"))],
        already_omitted_exchanges: 0,
        already_omitted_messages: 0,
        has_active_summary: false,
    };
    let default_policy = context_policy("", inspect_excerpt, stop);
    assert!(!default_policy.excerpts_enabled());
    assert_eq!(default_policy.plan_fit(&fit_input), Some(FitDecision::Budget(0)));

    let opted_in = default_policy.with_excerpts(true);
    assert!(opted_in.excerpts_enabled());
    assert_eq!(opted_in.plan_fit(&fit_input), Some(FitDecision::Budget(1)));
}

#[test]
fn hosted_context_policy_rejects_guests_without_context_or_config_imports() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), wat::parse_str("(component)").unwrap()).unwrap();
    let guest = HostedGuest::from_path(file.path(), None).unwrap();
    let policy = context_policy(
        "",
        "(i32.store8 (i32.const 0) (i32.const 0)) (i32.const 0)",
        "(i32.store8 (i32.const 64) (i32.const 1)) (i32.const 64)",
    );
    assert!(guest.with_policy(policy).is_err());
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(trogonai_skip_component_tests, ignore = "component tests are skipped")]
async fn hosted_context_policy_selects_exchanges_compacts_and_recovers_overflow_in_real_guest() {
    let path = support::required_component("trogonai-hosted-acp.wasm");
    let data = r#"
      (data (i32.const 256) "\00\00\00\00\02\00\00\00")
      (data (i32.const 300) "Compacted exchange 1.")
      (data (i32.const 350) "Overflow kept latest.")
    "#;
    let fit = r#"
      (i32.store8 (i32.const 0) (i32.const 3))
      (i32.store (i32.const 8) (i32.const 256))
      (i32.store (i32.const 12) (i32.const 2))
      (i32.store8 (i32.const 16) (i32.const 2))
      (i32.store (i32.const 20) (i32.const 300))
      (i32.store (i32.const 24) (i32.const 21))
      (i32.const 0)
    "#;
    let overflow = r#"
      (i32.store8 (i32.const 64) (i32.const 3))
      (i32.store (i32.const 68) (i32.const 260))
      (i32.store (i32.const 72) (i32.const 1))
      (i32.store8 (i32.const 76) (i32.const 2))
      (i32.store (i32.const 80) (i32.const 350))
      (i32.store (i32.const 84) (i32.const 21))
      (i32.const 64)
    "#;
    let history = json!([
        {"role":"user","text":"Keep intro"},
        {"role":"assistant","text":"Intro ok"},
        {"role":"user","text":"Middle huge"},
        {"role":"assistant","toolCalls":[{"id":"mid_call","name":"lookup","input":{"order":1}}]},
        {"role":"tool","toolCallId":"mid_call","name":"lookup","text":"Big payload","isError":false},
        {"role":"assistant","text":"Middle done"},
        {"role":"user","text":"Keep recent"},
        {"role":"assistant","toolCalls":[{"id":"recent_call","name":"lookup","input":{"order":2}}]},
        {"role":"tool","toolCallId":"recent_call","name":"lookup","text":"Fresh result","isError":false},
        {"role":"assistant","text":"Recent done"},
        {"role":"user","text":"Pending"}
    ]);
    let options = json!({
        "version": 1,
        "maxSteps": 1,
        "autoFitContext": true,
        "exportHistory": true,
        "history": history
    });

    let route = Arc::new(OverflowOnce::default());
    let model = model(route.clone()).unwrap();
    let advisor = context_policy(data, fit, overflow);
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
        let session = client.open_with(options).await;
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
    assert_eq!(approvals, 2);
    assert_eq!(sent.len(), 2);

    let first = sent[0].to_string();
    assert!(
        first.contains("[Compacted history summary]\\nCompacted exchange 1."),
        "{first}"
    );
    assert!(first.contains("Keep intro"), "{first}");
    assert!(
        !first.contains("Middle huge") && !first.contains("Big payload"),
        "{first}"
    );
    assert!(
        first.contains("Keep recent") && first.contains("recent_call") && first.contains("Fresh result"),
        "{first}"
    );
    assert!(first.contains("Pending") && first.contains("Correction 1"), "{first}");

    let retry = sent[1].to_string();
    assert!(
        retry.contains("[Compacted history summary]\\nOverflow kept latest."),
        "{retry}"
    );
    assert!(
        !retry.contains("Keep intro") && !retry.contains("Middle huge"),
        "{retry}"
    );
    assert!(
        retry.contains("Keep recent") && retry.contains("recent_call") && retry.contains("Fresh result"),
        "{retry}"
    );
    assert!(
        retry.contains("Pending") && retry.contains("Correction 1") && retry.contains("Correction 2"),
        "{retry}"
    );

    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    let metadata = &ended["result"]["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(metadata["omittedHistoryMessages"], 6);
    let exported = metadata["history"].as_array().unwrap();
    assert_eq!(&exported[..11], history.as_array().unwrap().as_slice());
    assert!(!metadata["history"].to_string().contains("[Compacted history summary]"));
    assert_eq!(exported[11]["text"], "Where is my order?");
    assert_eq!(exported[12]["text"], "Correction 1");
    assert_eq!(exported[13]["text"], "Correction 2");
    assert_eq!(exported[14]["text"], "Done.");
}
