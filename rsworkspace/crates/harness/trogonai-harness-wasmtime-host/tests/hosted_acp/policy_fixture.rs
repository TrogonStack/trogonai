use super::HostedPolicyComponent;

pub(super) fn policy(budget: &str, recovery: &str) -> HostedPolicyComponent {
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

pub(super) fn context_policy(data: &str, fit_body: &str, overflow_body: &str) -> HostedPolicyComponent {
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
