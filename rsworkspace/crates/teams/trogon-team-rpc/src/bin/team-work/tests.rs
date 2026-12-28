use super::*;

#[test]
fn opaque_references_reject_unbounded_or_control_input() -> anyhow::Result<()> {
    assert_eq!(opaque("task", "checkout-1")?, "checkout-1");
    assert_eq!(opaque("evidence_ref", "é".repeat(64))?.len(), 128);
    for value in ["", " leading", "trailing ", &"a".repeat(129), "bad\nid"] {
        assert!(opaque("ref", value).is_err());
    }
    Ok(())
}

#[test]
fn work_page_keeps_safe_fields_and_omits_unavailable_lease_expiry() {
    let page = work_page(WorkView {
        task_id: Some("task-1".into()),
        revision: Some(3),
        status: Some("claimed".into()),
        offer_id: Some("offer-1".into()),
        role_id: Some("implementer".into()),
        correlation_id: Some("corr-1".into()),
        evidence_ref: Some("ev-1".into()),
        required_capabilities: vec!["code".into()],
        offer_budget: Some(30),
        fencing_token: Some(1),
        holder_id: Some("remy".into()),
        acting_agent_id: Some("remy".into()),
        private_recipient_agent_id: None,
        claim_budget: None,
        claim_expires_at_ms: None,
        result_id: None,
        result_correlation_id: None,
        result_evidence_ref: None,
    });
    assert_eq!(page["task_id"], "task-1");
    assert_eq!(page["revision"], 3);
    assert_eq!(page["status"], "claimed");
    assert_eq!(page["fencing_token"], 1);
    assert_eq!(page["offer_budget"], 30);
    assert!(page.get("claim_expires_at_ms").is_none());
    assert!(page.get("claim_budget").is_none());
    assert_eq!(page["result_id"], Value::Null);
}

#[test]
fn claim_lease_fields_print_when_present_on_generated_views() {
    let page = work_page(WorkView {
        status: Some("claimed".into()),
        claim_budget: Some(30),
        claim_expires_at_ms: Some(1_700_000_000_000),
        ..Default::default()
    });
    assert_eq!(page["claim_expires_at_ms"], 1_700_000_000_000u64);
    assert_eq!(page["claim_budget"], 30);
}

#[test]
fn agent_work_access_requires_scope_and_rejects_administration_or_browser_identity() {
    let base = [
        "team-work",
        "--tenant",
        "demo",
        "--caller",
        "remy",
        "--connection",
        "conn",
        "--project",
        "shop",
        "--team",
        "checkout",
    ];
    let parse = |args: &[&str]| Options::try_parse_from(base.iter().chain(args));
    assert!(parse(&["list"]).is_ok());
    assert!(parse(&["list", "--page-size", "1"]).is_ok());
    assert!(parse(&["list", "--page-size", "128"]).is_ok());
    assert!(parse(&["list", "--page-size", "0"]).is_err());
    assert!(parse(&["list", "--page-size", "129"]).is_err());
    assert!(parse(&["list", "--after-task-id", "task-1"]).is_err());
    assert!(parse(&["list", "--page-size", "1", "--after-task-id", "task-1"]).is_ok());
    assert!(parse(&["claim-next", "--role", "reviewer", "--max-budget", "3"]).is_ok());
    assert!(parse(&["claim-next", "--role", "reviewer"]).is_err());
    assert!(parse(&["claim-next", "--max-budget", "3"]).is_err());
    assert!(parse(&["claim-next", "--role", "reviewer", "--max-budget", "0"]).is_err());
    for (seconds, valid) in [("0", false), ("1", true), ("300", true), ("301", false)] {
        assert_eq!(
            parse(&[
                "claim-next",
                "--role",
                "reviewer",
                "--max-budget",
                "3",
                "--wait-seconds",
                seconds
            ])
            .is_ok(),
            valid
        );
    }
    assert!(
        parse(&[
            "claim-next",
            "--role",
            "reviewer",
            "--max-budget",
            "3",
            "--task",
            "other"
        ])
        .is_err()
    );
    assert!(parse(&["list", "--task", "task-1"]).is_err());
    assert!(parse(&["get", "--task", "task-1"]).is_ok());
    assert!(parse(&["claim", "--task", "task-1", "--revision", "2", "--role", "implementer"]).is_ok());
    assert!(
        parse(&[
            "claim",
            "--task",
            "task-1",
            "--revision",
            "2",
            "--role",
            "implementer",
            "--budget",
            "30"
        ])
        .is_ok()
    );
    assert!(parse(&["renew", "--task", "task-1", "--revision", "3", "--fencing-token", "1"]).is_ok());
    assert!(
        parse(&[
            "complete",
            "--task",
            "task-1",
            "--revision",
            "4",
            "--fencing-token",
            "1",
            "--result-id",
            "result-1",
            "--correlation-id",
            "corr-2",
            "--evidence-ref",
            "ev-2"
        ])
        .is_ok()
    );
    assert!(parse(&["get-job", "--job", "job-1"]).is_ok());
    assert!(
        parse(&[
            "submit-step-result",
            "--job",
            "job-1",
            "--revision",
            "2",
            "--step-id",
            "implement",
            "--result-id",
            "result-1",
            "--evidence-ref",
            "ev-3"
        ])
        .is_ok()
    );
    assert!(
        parse(&[
            "submit-review",
            "--job",
            "job-1",
            "--revision",
            "3",
            "--panel-id",
            "review",
            "--review-id",
            "review-1",
            "--evidence-ref",
            "ev-4"
        ])
        .is_ok()
    );

    assert!(parse(&["claim", "--task", "task-1", "--revision", "0", "--role", "implementer"]).is_err());
    assert!(parse(&["renew", "--task", "task-1", "--revision", "1", "--fencing-token", "0"]).is_err());
    assert!(parse(&["offer", "--task", "task-1"]).is_err());
    assert!(parse(&["cancel", "--task", "task-1", "--revision", "1"]).is_err());
    assert!(parse(&["open-job", "--job", "job-1"]).is_err());
    assert!(parse(&["get", "--task", "task-1", "--browser", "1"]).is_err());
    assert!(parse(&["get", "--task", "task-1", "--sender", "quinn"]).is_err());
    assert!(parse(&["get", "--task", "task-1", "--session", "sess"]).is_err());
}

#[test]
fn offers_page_prints_only_safe_eligible_offer_metadata() -> anyhow::Result<()> {
    let page = offers_page(ListEligibleWorkResponse {
        offers: vec![
            EligibleWork {
                private_only: None,
                private_request_ready: None,
                task_id: Some("task-1".into()),
                revision: Some(2),
                role_id: Some("implementer".into()),
                offer_budget: Some(30),
            },
            EligibleWork {
                private_only: None,
                private_request_ready: None,
                task_id: Some("task-2".into()),
                revision: Some(1),
                role_id: Some("reviewer".into()),
                offer_budget: None,
            },
        ],
        next_after_task_id: None,
    })?;
    assert_eq!(page["offers"][0]["task_id"], "task-1");
    assert_eq!(page["offers"][0]["revision"], 2);
    assert_eq!(page["offers"][0]["role_id"], "implementer");
    assert_eq!(page["offers"][0]["offer_budget"], 30);
    assert_eq!(page["offers"][1]["task_id"], "task-2");
    assert_eq!(page["offers"][1]["offer_budget"], Value::Null);
    assert!(page["offers"][0].get("evidence_ref").is_none());
    assert!(page["offers"][0].get("holder_id").is_none());
    assert!(page["offers"][0].get("fencing_token").is_none());
    assert!(page["offers"][0].get("correlation_id").is_none());
    assert!(page.get("next_after_task_id").is_none());
    assert_eq!(page.as_object().map(Map::len), Some(1));
    Ok(())
}

#[test]
fn offers_page_prints_continuation_only_when_cursor_matches_last_offer() -> anyhow::Result<()> {
    let page = offers_page(ListEligibleWorkResponse {
        offers: vec![EligibleWork {
            private_only: None,
            private_request_ready: None,
            task_id: Some("task-2".into()),
            revision: Some(1),
            role_id: Some("reviewer".into()),
            offer_budget: Some(10),
        }],
        next_after_task_id: Some("task-2".into()),
    })?;
    assert_eq!(page["next_after_task_id"], "task-2");
    assert_eq!(page.as_object().map(Map::len), Some(2));

    for next_after_task_id in [
        Some("task-1".into()),
        Some(String::new()),
        Some(" leading".into()),
        Some("bad\nid".into()),
        Some("a".repeat(129)),
    ] {
        assert!(
            offers_page(ListEligibleWorkResponse {
                offers: vec![EligibleWork {
                    private_only: None,
                    private_request_ready: None,
                    task_id: Some("task-2".into()),
                    revision: Some(1),
                    role_id: Some("reviewer".into()),
                    offer_budget: Some(10),
                }],
                next_after_task_id,
            })
            .is_err()
        );
    }
    assert!(
        offers_page(ListEligibleWorkResponse {
            offers: vec![],
            next_after_task_id: Some("task-2".into()),
        })
        .is_err()
    );
    Ok(())
}

#[test]
fn job_page_projects_only_safe_structured_fields() {
    let page = job_page(JobView {
        job_id: Some("job-1".into()),
        revision: Some(2),
        status: Some("open".into()),
        plan: JobPlan {
            request_id: Some("plan-1".into()),
            steps: vec![JobStepDef {
                step_id: Some("implement".into()),
                assignee_agent_id: Some("agent:remy".into()),
                depends_on: vec![],
            }],
            panels: vec![],
        }
        .into(),
        steps: vec![JobStepView {
            step_id: Some("implement".into()),
            assignee_agent_id: Some("agent:remy".into()),
            status: Some("active".into()),
            result_id: None,
            evidence_ref: None,
        }],
        panels: vec![],
    });
    assert_eq!(page["job_id"], "job-1");
    assert_eq!(page["revision"], 2);
    assert_eq!(page["status"], "open");
    assert_eq!(page["plan"]["request_id"], "plan-1");
    assert_eq!(page["steps"][0]["step_id"], "implement");
    assert_eq!(page["steps"][0]["status"], "active");
}
