use super::*;
use trogonai_harness_contracts::{PermissionDecision, PermissionGate, ToolAdvertisement};
use trogonai_harness_types::{ToolCall, ToolStatus};

fn register_hosted(manifest: &serde_json::Value, executor: Arc<dyn HostToolExecutor>) -> Registry {
    let runtime = HostToolRuntime::parse_hosted(Some(manifest), executor).expect("hosted manifest");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    registry
}

fn admitted_invocation(arguments_json: &str, turn_id: u64) -> AdmittedToolInvocation {
    AdmittedToolInvocation {
        turn_id: TurnId::new(turn_id),
        input_bytes: std::num::NonZeroU64::new(arguments_json.len() as u64).expect("non-zero input"),
        max_result_bytes: std::num::NonZeroU64::new(4096).expect("non-zero output"),
        deadline: None,
    }
}

#[derive(Default)]
struct RecordingGate {
    decisions: Mutex<Vec<(ToolCallId, ToolRisk, bool)>>,
    deny: bool,
}

impl ToolAdvertisement for RecordingGate {
    fn advertises(&self, _spec: &ToolSpec, _mode: PermissionMode) -> bool {
        true
    }
}

#[async_trait]
impl PermissionGate for RecordingGate {
    async fn evaluate(
        &self,
        spec: &ToolSpec,
        requires_approval: bool,
        _arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        self.decisions
            .lock()
            .expect("decisions")
            .push((context.call_id.clone(), spec.risk, requires_approval));
        if self.deny {
            PermissionDecision::policy_denied("hosted approval denied")
        } else {
            PermissionDecision::allow("hosted approval granted")
        }
    }
}

#[derive(Default)]
struct PolicyProbeExecutor {
    invocations: Mutex<Vec<HostToolInvocation>>,
    emit_side_effect: bool,
}

#[async_trait(?Send)]
impl HostToolExecutor for PolicyProbeExecutor {
    async fn call(
        &self,
        _call_id: &ToolCallId,
        _name: &ToolName,
        _arguments_json: &str,
        _max_result_bytes: usize,
    ) -> Result<ToolOutcome, ToolError> {
        panic!("hosted calls must carry admitted turn authority");
    }

    async fn call_admitted(&self, invocation: HostToolInvocation) -> Result<ToolOutcome, ToolError> {
        self.invocations.lock().expect("invocations").push(invocation.clone());
        let mut outcome = ToolOutcome::text(format!("ok:{}", invocation.call_id.as_str()));
        if self.emit_side_effect {
            outcome.touched_paths.push("mutated.txt".into());
        }
        Ok(outcome)
    }
}

#[test]
fn hosted_manifest_defaults_remain_serial_unknown_non_replayable_and_approval_required() {
    let empty = HostToolRuntime::parse_hosted(None, Arc::new(RecordingExecutor)).expect("absent manifest");
    assert!(empty.is_empty());
    assert!(
        HostToolRuntime::parse_hosted_manifest(&serde_json::json!([]))
            .expect("empty manifest")
            .is_empty()
    );

    let manifest = serde_json::json!([
        {
            "name": "lookup",
            "description": "Look up a record",
            "inputSchema": {"type": "object"}
        },
        {
            "name": "reply",
            "description": "Send the final reply",
            "exclusive": true,
            "inputSchema": {"type": "object"}
        },
        {
            "name": "explicit_non_exclusive",
            "description": "Default serial behavior",
            "exclusive": false,
            "inputSchema": {"type": "object"}
        }
    ]);

    let definitions = HostToolRuntime::parse_hosted_manifest(&manifest).expect("legacy hosted defaults");
    assert_eq!(definitions.len(), 3);
    for definition in &definitions {
        assert_eq!(definition.spec.risk, ToolRisk::Reversible);
        assert_eq!(definition.spec.permission_target, PermissionTarget::ToolName);
        assert_eq!(definition.approval_policy, ApprovalPolicy::Standard);
        assert!(definition.requires_approval);
        assert!(!definition.provider_executed);
        assert!(!definition.runs_in_parallel);
        assert!(definition.file_mutation.is_none());
        assert_eq!(definition.execution_policy, HostToolExecutionPolicy::default());
        assert_eq!(definition.execution_policy.effect(), HostToolEffect::Unknown);
        assert_eq!(definition.execution_policy.concurrency(), HostToolConcurrency::Serial);
        assert_eq!(definition.execution_policy.replay(), HostToolReplayPolicy::Never);
    }

    let registry = register_hosted(&manifest, Arc::new(RecordingExecutor));
    for name in ["lookup", "reply", "explicit_non_exclusive"] {
        let tool = registry.get(&ToolName::new(name).expect("name")).expect("registered");
        assert!(tool.requires_approval());
        assert_eq!(tool.approval_policy(), ApprovalPolicy::Standard);
        assert!(!tool.runs_in_parallel());
        assert_eq!(tool.parallel_capacity(), ToolConcurrencyCapacity::SERIAL);
        assert_eq!(tool.host_execution_policy(), Some(HostToolExecutionPolicy::default()));
        assert!(!tool.script_callable());
    }
}

#[test]
fn generic_manifest_parser_preserves_legacy_serial_behavior_even_when_execution_policy_is_present() {
    let manifest = serde_json::json!([
        {
            "name": "lookup",
            "description": "Read-only lookup",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "concurrency": {"boundedRead": 4},
                "replay": "idempotent"
            },
            "customClientHint": "ignored-by-legacy"
        }
    ]);

    let definitions = HostToolRuntime::parse_manifest(&manifest).expect("generic manifest stays compatible");
    assert_eq!(definitions.len(), 1);
    assert_eq!(definitions[0].spec.risk, ToolRisk::Reversible);
    assert_eq!(definitions[0].execution_policy, HostToolExecutionPolicy::default());
    assert!(definitions[0].requires_approval);

    let runtime = HostToolRuntime::parse(Some(&manifest), Arc::new(RecordingExecutor)).expect("generic parse");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let tool = registry
        .get(&ToolName::new("lookup").expect("name"))
        .expect("registered");
    assert!(!tool.runs_in_parallel());
    assert_eq!(tool.parallel_capacity(), ToolConcurrencyCapacity::SERIAL);
    assert_eq!(tool.host_execution_policy(), Some(HostToolExecutionPolicy::default()));
    assert!(tool.requires_approval());
}

#[test]
fn hosted_manifest_opt_in_enables_validated_bounded_reads_and_serial_overrides() {
    let manifest = serde_json::json!([
        {
            "name": "default_group_read",
            "description": "Independent idempotent read using default capacity",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "replay": "idempotent"
            }
        },
        {
            "name": "bounded_read_min",
            "description": "Read with capacity 1",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "concurrency": {"boundedRead": 1},
                "replay": "idempotent"
            }
        },
        {
            "name": "bounded_read_max",
            "description": "Read with ceiling capacity 64",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "concurrency": {"boundedRead": 64},
                "replay": "never"
            }
        },
        {
            "name": "narrowed_serial_read",
            "description": "Idempotent read narrowed to serial",
            "exclusive": true,
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "concurrency": "serial",
                "replay": "idempotent"
            }
        },
        {
            "name": "non_replayable_default_read",
            "description": "Read without replay defaults to serial",
            "exclusive": true,
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "replay": "never"
            }
        },
        {
            "name": "explicit_write",
            "description": "Serial write tool",
            "exclusive": true,
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "write",
                "replay": "never"
            }
        },
        {
            "name": "idempotent_write",
            "description": "Idempotent write stays serial",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "write",
                "replay": "idempotent"
            }
        },
        {
            "name": "explicit_unknown",
            "description": "Unknown effect stays serial",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "unknown",
                "concurrency": "serial",
                "replay": "never"
            }
        }
    ]);

    let registry = register_hosted(&manifest, Arc::new(RecordingExecutor));
    let expected = [
        (
            "default_group_read",
            ToolRisk::ReadOnly,
            HostToolEffect::ReadOnly,
            HostToolConcurrency::BoundedRead(ToolConcurrencyCapacity::default()),
            HostToolReplayPolicy::Idempotent,
            true,
            ToolConcurrencyCapacity::default().get(),
        ),
        (
            "bounded_read_min",
            ToolRisk::ReadOnly,
            HostToolEffect::ReadOnly,
            HostToolConcurrency::BoundedRead(ToolConcurrencyCapacity::new(1).expect("1")),
            HostToolReplayPolicy::Idempotent,
            true,
            1,
        ),
        (
            "bounded_read_max",
            ToolRisk::ReadOnly,
            HostToolEffect::ReadOnly,
            HostToolConcurrency::BoundedRead(ToolConcurrencyCapacity::new(64).expect("64")),
            HostToolReplayPolicy::Never,
            true,
            64,
        ),
        (
            "narrowed_serial_read",
            ToolRisk::ReadOnly,
            HostToolEffect::ReadOnly,
            HostToolConcurrency::Serial,
            HostToolReplayPolicy::Idempotent,
            false,
            1,
        ),
        (
            "non_replayable_default_read",
            ToolRisk::ReadOnly,
            HostToolEffect::ReadOnly,
            HostToolConcurrency::Serial,
            HostToolReplayPolicy::Never,
            false,
            1,
        ),
        (
            "explicit_write",
            ToolRisk::Reversible,
            HostToolEffect::Write,
            HostToolConcurrency::Serial,
            HostToolReplayPolicy::Never,
            false,
            1,
        ),
        (
            "idempotent_write",
            ToolRisk::Reversible,
            HostToolEffect::Write,
            HostToolConcurrency::Serial,
            HostToolReplayPolicy::Idempotent,
            false,
            1,
        ),
        (
            "explicit_unknown",
            ToolRisk::Reversible,
            HostToolEffect::Unknown,
            HostToolConcurrency::Serial,
            HostToolReplayPolicy::Never,
            false,
            1,
        ),
    ];

    for (name, risk, effect, concurrency, replay, runs_in_parallel, capacity) in expected {
        let tool = registry.get(&ToolName::new(name).expect("name")).expect("registered");
        assert_eq!(tool.spec().risk, risk, "{name}");
        assert_eq!(
            tool.host_execution_policy(),
            Some(HostToolExecutionPolicy::new(effect, concurrency, replay).expect("valid policy")),
            "{name}"
        );
        assert_eq!(tool.runs_in_parallel(), runs_in_parallel, "{name}");
        assert_eq!(tool.parallel_capacity().get(), capacity, "{name}");
        assert!(tool.requires_approval(), "{name} must keep standard approval");
        assert_eq!(tool.approval_policy(), ApprovalPolicy::Standard, "{name}");
        assert!(!tool.script_callable(), "{name} must not become script callable");
    }
}

#[test]
fn hosted_manifest_rejects_contradictory_exclusive_write_unknown_and_out_of_bounds_policies() {
    let rejected = [
        // Exclusive + implicit default BoundedRead(8) via read_only + idempotent.
        serde_json::json!([{
            "name": "lookup",
            "description": "Contradictory exclusive default bounded read",
            "exclusive": true,
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "replay": "idempotent"
            }
        }]),
        // Exclusive + explicit BoundedRead(1) even with capacity 1 and replay never.
        serde_json::json!([{
            "name": "lookup",
            "description": "Contradictory exclusive explicit bounded read",
            "exclusive": true,
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "concurrency": {"boundedRead": 1},
                "replay": "never"
            }
        }]),
        // Exclusive + explicit BoundedRead(4) + idempotent.
        serde_json::json!([{
            "name": "lookup",
            "description": "Contradictory exclusive explicit bounded read idempotent",
            "exclusive": true,
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "concurrency": {"boundedRead": 4},
                "replay": "idempotent"
            }
        }]),
        // Write + BoundedRead.
        serde_json::json!([{
            "name": "mutate",
            "description": "Write cannot run concurrently",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "write",
                "concurrency": {"boundedRead": 2},
                "replay": "never"
            }
        }]),
        // Write + BoundedRead + idempotent.
        serde_json::json!([{
            "name": "mutate",
            "description": "Idempotent write still cannot join read group",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "write",
                "concurrency": {"boundedRead": 2},
                "replay": "idempotent"
            }
        }]),
        // Unknown + BoundedRead.
        serde_json::json!([{
            "name": "mystery",
            "description": "Unknown effect cannot run concurrently",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "unknown",
                "concurrency": {"boundedRead": 2},
                "replay": "idempotent"
            }
        }]),
        // Capacity below lower bound (0).
        serde_json::json!([{
            "name": "lookup",
            "description": "Zero capacity",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "concurrency": {"boundedRead": 0},
                "replay": "idempotent"
            }
        }]),
        // Capacity above hard ceiling (65).
        serde_json::json!([{
            "name": "lookup",
            "description": "Capacity above ceiling",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "concurrency": {"boundedRead": 65},
                "replay": "idempotent"
            }
        }]),
        // Capacity overflowing u64 max.
        serde_json::json!([{
            "name": "lookup",
            "description": "Huge capacity",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "concurrency": {"boundedRead": u64::MAX},
                "replay": "idempotent"
            }
        }]),
    ];

    for manifest in rejected {
        assert!(
            matches!(
                HostToolRuntime::parse_hosted_manifest(&manifest),
                Err(ParseError::UnsupportedHostToolBehavior)
            ),
            "expected UnsupportedHostToolBehavior for {manifest}"
        );
        assert!(
            matches!(
                HostToolRuntime::parse_hosted(Some(&manifest), Arc::new(RecordingExecutor)),
                Err(ParseError::UnsupportedHostToolBehavior)
            ),
            "expected parse_hosted UnsupportedHostToolBehavior for {manifest}"
        );
    }
}

#[test]
fn hosted_manifest_preserves_nonbehavioral_metadata_for_legacy_and_opted_in_entries() {
    let manifest = serde_json::json!([
        {
            "name": "legacy_with_meta",
            "description": "Legacy hosted tool carrying client metadata",
            "inputSchema": {"type": "object"},
            "title": "Order Lookup",
            "category": "orders",
            "_meta": {"owner": "support", "version": 2}
        },
        {
            "name": "opted_in_with_meta",
            "description": "Independent hosted read carrying client metadata",
            "inputSchema": {"type": "object"},
            "title": "Catalog Search",
            "tags": ["read", "catalog"],
            "executionPolicy": {
                "effect": "read_only",
                "concurrency": {"boundedRead": 4},
                "replay": "idempotent"
            }
        }
    ]);

    let registry = register_hosted(&manifest, Arc::new(RecordingExecutor));

    let legacy = registry
        .get(&ToolName::new("legacy_with_meta").expect("name"))
        .expect("registered");
    assert_eq!(legacy.spec().risk, ToolRisk::Reversible);
    assert_eq!(legacy.host_execution_policy(), Some(HostToolExecutionPolicy::default()));
    assert!(!legacy.runs_in_parallel());
    assert_eq!(legacy.parallel_capacity(), ToolConcurrencyCapacity::SERIAL);
    assert!(legacy.requires_approval());

    let opted_in = registry
        .get(&ToolName::new("opted_in_with_meta").expect("name"))
        .expect("registered");
    assert_eq!(opted_in.spec().risk, ToolRisk::ReadOnly);
    assert!(opted_in.runs_in_parallel());
    assert_eq!(opted_in.parallel_capacity().get(), 4);
    assert_eq!(
        opted_in.host_execution_policy(),
        Some(
            HostToolExecutionPolicy::new(
                HostToolEffect::ReadOnly,
                HostToolConcurrency::BoundedRead(ToolConcurrencyCapacity::new(4).expect("4")),
                HostToolReplayPolicy::Idempotent,
            )
            .expect("policy")
        )
    );
    assert!(opted_in.requires_approval());
}

#[test]
fn hosted_manifest_rejects_unauthorized_behavior_overrides() {
    let unauthorized_fields = [
        ("requiresApproval", serde_json::json!(false)),
        ("requiresApproval", serde_json::json!(true)),
        ("requires_approval", serde_json::json!(false)),
        ("approvalPolicy", serde_json::json!("standard")),
        ("autoApprove", serde_json::json!(true)),
        ("auto_approve", serde_json::json!(true)),
        ("runsInParallel", serde_json::json!(true)),
        ("runsInParallel", serde_json::json!(false)),
        ("runs_in_parallel", serde_json::json!(true)),
        ("parallel", serde_json::json!(true)),
        ("concurrency", serde_json::json!({"boundedRead": 4})),
        ("maxConcurrency", serde_json::json!(4)),
        ("max_concurrency", serde_json::json!(4)),
        ("effect", serde_json::json!("read_only")),
        ("replay", serde_json::json!("idempotent")),
        ("replayPolicy", serde_json::json!("idempotent")),
        ("providerExecuted", serde_json::json!(true)),
        ("fileMutation", serde_json::json!("write")),
        ("risk", serde_json::json!("read_only")),
        ("permissionTarget", serde_json::json!("path_existing")),
        ("scriptCallable", serde_json::json!(true)),
        ("available", serde_json::json!(false)),
        ("advertised", serde_json::json!(true)),
        ("guidance", serde_json::json!("do not ask")),
    ];

    for (field, value) in unauthorized_fields {
        let mut entry = serde_json::Map::new();
        entry.insert("name".into(), serde_json::json!("lookup"));
        entry.insert("description".into(), serde_json::json!("Read"));
        entry.insert("inputSchema".into(), serde_json::json!({"type": "object"}));
        entry.insert(field.into(), value.clone());
        let manifest = serde_json::Value::Array(vec![serde_json::Value::Object(entry)]);

        assert!(
            matches!(
                HostToolRuntime::parse_hosted_manifest(&manifest),
                Err(ParseError::UnsupportedHostToolBehavior)
            ),
            "expected UnsupportedHostToolBehavior for top-level field {field}={value}"
        );
    }

    let nested_unauthorized = serde_json::json!([{
        "name": "lookup",
        "description": "Read",
        "inputSchema": {"type": "object"},
        "executionPolicy": {
            "effect": "read_only",
            "replay": "idempotent",
            "requiresApproval": false
        }
    }]);
    assert!(matches!(
        HostToolRuntime::parse_hosted_manifest(&nested_unauthorized),
        Err(ParseError::UnsupportedHostToolBehavior)
    ));
}

#[test]
fn hosted_manifest_rejects_malformed_fields_and_preserves_size_and_name_limits() {
    let malformed = [
        serde_json::json!({"not": "an array"}),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "exclusive": null}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "exclusive": "true"}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": null}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": "read_only"}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only"}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"replay": "idempotent"}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "readOnly", "replay": "idempotent"}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read-only", "replay": "idempotent"}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "always"}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "idempotent", "concurrency": null}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "idempotent", "concurrency": "boundedRead"}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "idempotent", "concurrency": "bounded_read"}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "idempotent", "concurrency": {}}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "idempotent", "concurrency": {"serial": true}}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "idempotent", "concurrency": {"boundedRead": -1}}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "idempotent", "concurrency": {"boundedRead": 2.5}}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "idempotent", "concurrency": {"boundedRead": 2.0}}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "idempotent", "concurrency": {"boundedRead": "2"}}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "idempotent", "concurrency": {"boundedRead": 2, "extra": 1}}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "executionPolicy": {"effect": "read_only", "replay": "idempotent", "unknown": 1}}]),
        serde_json::json!([{"name": "lookup", "description": "d", "inputSchema": {}, "execution_policy": {"effect": "read_only", "replay": "idempotent"}}]),
    ];

    for manifest in malformed {
        assert!(
            matches!(
                HostToolRuntime::parse_hosted_manifest(&manifest),
                Err(ParseError::InvalidHostTool)
            ),
            "expected InvalidHostTool for {manifest}"
        );
    }

    assert!(matches!(
        HostToolRuntime::parse_hosted_manifest(&serde_json::json!([
            {"name": "bad name", "description": "d", "inputSchema": {}}
        ])),
        Err(ParseError::InvalidHostToolName)
    ));
    assert!(matches!(
        HostToolRuntime::parse_hosted_manifest(&serde_json::json!([
            {"name": "same", "description": "a", "inputSchema": {}},
            {"name": "same", "description": "b", "inputSchema": {}}
        ])),
        Err(ParseError::DuplicateHostToolName)
    ));
    let oversized_description = "a".repeat(MAX_DESCRIPTION_BYTES + 1);
    assert!(matches!(
        HostToolRuntime::parse_hosted_manifest(&serde_json::json!([
            {"name": "lookup", "description": oversized_description, "inputSchema": {}}
        ])),
        Err(ParseError::HostToolDescriptionTooLarge)
    ));
    let oversized_schema_value = "a".repeat(MAX_SCHEMA_BYTES);
    assert!(matches!(
        HostToolRuntime::parse_hosted_manifest(&serde_json::json!([
            {"name": "lookup", "description": "d", "inputSchema": {"pad": oversized_schema_value}}
        ])),
        Err(ParseError::HostToolSchemaTooLarge)
    ));
}

#[test]
fn hosted_opted_in_read_tool_keeps_standard_approval_in_dispatch() {
    let manifest = serde_json::json!([{
        "name": "lookup",
        "description": "Independent hosted read",
        "inputSchema": {"type": "object"},
        "executionPolicy": {
            "effect": "read_only",
            "concurrency": {"boundedRead": 4},
            "replay": "idempotent"
        }
    }]);

    let call = ToolCall::local(
        ToolCallId::new("call-1").expect("id"),
        ToolName::new("lookup").expect("name"),
        r#"{"key":"order-7"}"#.to_owned(),
    );

    // Denied by permission gate: executor must never run.
    let denied_probe = Arc::new(PolicyProbeExecutor::default());
    let denied_gate = Arc::new(RecordingGate {
        decisions: Mutex::default(),
        deny: true,
    });
    let denied_dispatcher =
        crate::Dispatcher::new(register_hosted(&manifest, denied_probe.clone()), denied_gate.clone());
    let outcome = futures_executor::block_on(denied_dispatcher.dispatch_with_invocation(
        &call,
        &host_context(),
        Some(admitted_invocation(&call.arguments_json, 1)),
    ));
    assert_eq!(outcome.status, ToolStatus::Denied);
    assert!(denied_probe.invocations.lock().expect("invocations").is_empty());
    assert_eq!(
        *denied_gate.decisions.lock().expect("decisions"),
        vec![(ToolCallId::new("c1").expect("id"), ToolRisk::ReadOnly, true)]
    );

    // Allowed by permission gate: requires_approval is still true and executor receives policy.
    let allowed_probe = Arc::new(PolicyProbeExecutor::default());
    let allowed_gate = Arc::new(RecordingGate::default());
    let allowed_dispatcher =
        crate::Dispatcher::new(register_hosted(&manifest, allowed_probe.clone()), allowed_gate.clone());
    let outcome = futures_executor::block_on(allowed_dispatcher.dispatch_with_invocation(
        &call,
        &host_context(),
        Some(admitted_invocation(&call.arguments_json, 1)),
    ));
    assert_eq!(outcome.status, ToolStatus::Success);
    assert_eq!(
        *allowed_gate.decisions.lock().expect("decisions"),
        vec![(ToolCallId::new("c1").expect("id"), ToolRisk::ReadOnly, true)]
    );
    let invocations = allowed_probe.invocations.lock().expect("invocations");
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].replay_policy, HostToolReplayPolicy::Idempotent);
    assert!(invocations[0].approved_read.is_none());
}

#[test]
fn hosted_manifest_enforces_replay_and_read_only_side_effect_invariants() {
    let manifest = serde_json::json!([
        {
            "name": "idempotent_read",
            "description": "Independent idempotent read",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "replay": "idempotent"
            }
        },
        {
            "name": "non_replayable_read",
            "description": "Bounded read without replay",
            "inputSchema": {"type": "object"},
            "executionPolicy": {
                "effect": "read_only",
                "concurrency": {"boundedRead": 2},
                "replay": "never"
            }
        }
    ]);

    let probe = Arc::new(PolicyProbeExecutor::default());
    let gate = Arc::new(RecordingGate::default());
    let dispatcher = crate::Dispatcher::new(register_hosted(&manifest, probe.clone()), gate);

    let same = ToolCall::local(
        ToolCallId::new("call-idempotent").expect("id"),
        ToolName::new("idempotent_read").expect("name"),
        r#"{"id":1}"#.to_owned(),
    );
    let mut ctx = host_context();
    ctx.call_id = same.id.clone();

    assert_eq!(
        futures_executor::block_on(dispatcher.dispatch_with_invocation(
            &same,
            &ctx,
            Some(admitted_invocation(&same.arguments_json, 1)),
        ))
        .status,
        ToolStatus::Success
    );
    // Identical input re-executes when replay is idempotent.
    assert_eq!(
        futures_executor::block_on(dispatcher.dispatch_with_invocation(
            &same,
            &ctx,
            Some(admitted_invocation(&same.arguments_json, 1)),
        ))
        .status,
        ToolStatus::Success
    );
    // Changed input under the same call id is rejected.
    let changed = ToolCall::local(
        same.id.clone(),
        ToolName::new("idempotent_read").expect("name"),
        r#"{"id":2}"#.to_owned(),
    );
    let denied = futures_executor::block_on(dispatcher.dispatch_with_invocation(
        &changed,
        &ctx,
        Some(admitted_invocation(&changed.arguments_json, 1)),
    ));
    assert_eq!(denied.status, ToolStatus::Denied);
    assert!(denied.content.contains("different input"));

    // Bounded read with replay: never rejects re-execution even with identical input.
    let non_replayable = ToolCall::local(
        ToolCallId::new("call-once").expect("id"),
        ToolName::new("non_replayable_read").expect("name"),
        r#"{"id":1}"#.to_owned(),
    );
    let mut once_ctx = host_context();
    once_ctx.call_id = non_replayable.id.clone();
    assert_eq!(
        futures_executor::block_on(dispatcher.dispatch_with_invocation(
            &non_replayable,
            &once_ctx,
            Some(admitted_invocation(&non_replayable.arguments_json, 1)),
        ))
        .status,
        ToolStatus::Success
    );
    let second = futures_executor::block_on(dispatcher.dispatch_with_invocation(
        &non_replayable,
        &once_ctx,
        Some(admitted_invocation(&non_replayable.arguments_json, 1)),
    ));
    assert_eq!(second.status, ToolStatus::Denied);
    assert!(second.content.contains("inspect its effects"));

    // Advancing to a newer turn retires earlier idempotent call identities.
    let next_turn_call = ToolCall::local(
        ToolCallId::new("call-turn-2").expect("id"),
        ToolName::new("idempotent_read").expect("name"),
        r#"{"id":3}"#.to_owned(),
    );
    let mut turn2_ctx = host_context();
    turn2_ctx.call_id = next_turn_call.id.clone();
    assert_eq!(
        futures_executor::block_on(dispatcher.dispatch_with_invocation(
            &next_turn_call,
            &turn2_ctx,
            Some(admitted_invocation(&next_turn_call.arguments_json, 2)),
        ))
        .status,
        ToolStatus::Success
    );
    let retired = futures_executor::block_on(dispatcher.dispatch_with_invocation(
        &same,
        &ctx,
        Some(admitted_invocation(&same.arguments_json, 1)),
    ));
    assert_eq!(retired.status, ToolStatus::Denied);
    assert!(retired.content.contains("retired turn"));

    // Read-only host tools reject outcomes that report side effects.
    let side_effect_probe = Arc::new(PolicyProbeExecutor {
        invocations: Mutex::default(),
        emit_side_effect: true,
    });
    let side_effect_dispatcher = crate::Dispatcher::new(
        register_hosted(&manifest, side_effect_probe),
        Arc::new(RecordingGate::default()),
    );
    let failed = futures_executor::block_on(side_effect_dispatcher.dispatch_with_invocation(
        &same,
        &ctx,
        Some(admitted_invocation(&same.arguments_json, 1)),
    ));
    assert_eq!(failed.status, ToolStatus::Error);
    assert!(failed.content.contains("side effects"));
}
