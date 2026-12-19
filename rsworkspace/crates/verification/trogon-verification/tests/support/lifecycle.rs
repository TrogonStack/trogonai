use trogon_verification::lifecycle::probe_operation;
use trogon_verification::wire::{lifecycle_command::Action, *};

pub type Step = (&'static str, &'static str, Action);

pub fn lifecycle_steps() -> Vec<Step> {
    vec![
        (
            "change",
            "author",
            Action::OpenChange(OpenChange {
                design_ref: "design-v1".into(),
                gate_ref: "gate".into(),
                policy_ref: "policy-v1".into(),
                design_claims: vec!["design-proof".into()],
                implementation_claims: vec!["source-proof".into()],
                ..Default::default()
            }),
        ),
        (
            "change",
            "designer",
            Action::ApproveDesign(ApproveDesign {
                design_ref: "design-v1".into(),
                approval_ref: "review".into(),
            }),
        ),
        (
            "change",
            "engineering",
            Action::RequestImplementation(RequestImplementation {
                request_key: "brief".into(),
                base_ref: "base".into(),
                contract_ref: "contract".into(),
                destination: "board".into(),
                max_attempts: 2,
                deadline: 900,
            }),
        ),
        (
            "change",
            "board",
            Action::LinkIssue(LinkIssue {
                request_key: "brief".into(),
                issue_ref: "issue".into(),
                link_ref: "brief-ack".into(),
            }),
        ),
        (
            "change",
            "board",
            Action::StartPatchAttempt(StartPatchAttempt {
                issue_ref: "issue".into(),
                board_task_id: "coding-task".into(),
                epoch: 2,
                principal_id: "dev".into(),
                claim_ref: "lease".into(),
                base_ref: "base".into(),
                profile_ref: "sandbox".into(),
                launch_key: "launch".into(),
                expires_at: 800,
            }),
        ),
        (
            "change",
            "board",
            Action::SubmitPatch(SubmitPatch {
                board_task_id: "coding-task".into(),
                epoch: 2,
                principal_id: "dev".into(),
                launch_key: "launch".into(),
                completion_ref: "completion".into(),
                patch_ref: "patch".into(),
                run_ref: "harness".into(),
                controls_ref: "controls".into(),
                source_ref: "source-v1".into(),
                accepted_at: 100,
            }),
        ),
        (
            "change",
            "reviewer",
            Action::AcceptSource(AcceptSource {
                patch_ref: "patch".into(),
                source_ref: "source-v1".into(),
                review_ref: "code-review".into(),
                replay_ref: "regression".into(),
            }),
        ),
        (
            "change",
            "gate",
            Action::ConfirmCandidate(ConfirmCandidate {
                candidate_ref: "candidate".into(),
                design_ref: "design-v1".into(),
                source_ref: "source-v1".into(),
                packet_ref: "checks".into(),
            }),
        ),
        (
            "release",
            "operator",
            Action::RequestBuild(RequestBuild {
                plan: Some(ReleasePlan {
                    change_id: "change".into(),
                    candidate_ref: "candidate".into(),
                    source_ref: "source-v1".into(),
                    plan_ref: "plan".into(),
                    target_id: "scheduler".into(),
                    baseline_generation: 0,
                    baseline_ref: "empty".into(),
                    builder_id: "builder".into(),
                    check_items: vec!["codec".into(), "replay".into()],
                    probe_slots: vec!["resume".into(), "reject".into()],
                    deadline: 1000,
                }),
                build_key: "compile".into(),
            }),
        ),
        (
            "release",
            "builder",
            Action::RecordBuild(RecordBuild {
                build_key: "compile".into(),
                source_ref: "source-v1".into(),
                artifact_ref: "wasm".into(),
                provenance_ref: "provenance".into(),
            }),
        ),
        (
            "release",
            "checker",
            Action::RecordArtifactChecks(RecordArtifactChecks {
                artifact_ref: "wasm".into(),
                checked_items: vec!["codec".into(), "replay".into()],
                results_ref: "tests".into(),
                compatibility_ref: "history".into(),
                checker_ref: "checker-receipt".into(),
                passed: true,
            }),
        ),
        (
            "release",
            "shipper",
            Action::ApproveRelease(ApproveRelease {
                candidate_ref: "candidate".into(),
                plan_ref: "plan".into(),
                artifact_ref: "wasm".into(),
                packet_ref: "report".into(),
                approval_ref: "approved".into(),
                expires_at: 900,
                grant_refs: vec![],
            }),
        ),
        (
            "scheduler",
            "controller",
            Action::StartDeployment(StartDeployment {
                release_id: "release".into(),
                generation: 1,
                approval_ref: "approved".into(),
                plan_ref: "plan".into(),
                artifact_ref: "wasm".into(),
                baseline_ref: "empty".into(),
            }),
        ),
        (
            "scheduler",
            "controller",
            Action::AuthorizeApply(AuthorizeApply {
                generation: 1,
                authority_ref: "approved".into(),
                operation: "install".into(),
            }),
        ),
        (
            "scheduler",
            "observer",
            Action::RecordActivation(RecordActivation {
                generation: 1,
                operation: "install".into(),
                artifact_ref: "wasm".into(),
                deployment_ref: "instance".into(),
                isolation_ref: "isolated".into(),
                probe_slots: vec!["resume".into(), "reject".into()],
            }),
        ),
        (
            "scheduler",
            "runner",
            Action::RecordProbe(RecordProbe {
                generation: 1,
                deployment_ref: "instance".into(),
                slot: "resume".into(),
                operation: probe_operation("install", "resume"),
                evidence_ref: "positive".into(),
                passed: true,
            }),
        ),
        (
            "scheduler",
            "runner",
            Action::RecordProbe(RecordProbe {
                generation: 1,
                deployment_ref: "instance".into(),
                slot: "reject".into(),
                operation: probe_operation("install", "reject"),
                evidence_ref: "negative".into(),
                passed: true,
            }),
        ),
        (
            "scheduler",
            "controller",
            Action::AuthorizeTraffic(AuthorizeTraffic {
                generation: 1,
                deployment_ref: "instance".into(),
                authority_ref: "approved".into(),
                operation: "route".into(),
            }),
        ),
        (
            "scheduler",
            "observer",
            Action::CompleteDeployment(CompleteDeployment {
                generation: 1,
                deployment_ref: "instance".into(),
                operation: "route".into(),
                routing_ref: "route-proof".into(),
                health_ref: "live".into(),
            }),
        ),
    ]
}
