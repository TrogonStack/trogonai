use super::constants::SUITE;
use super::digest;
use anyhow::{Context, Result, ensure};
use trogon_decider_test::{
    ErrorExpectation, Scenario, Step, Suite, Then,
    conformance::{OutputFormat, Strictness, run_suite},
};

pub(super) fn suite_digest() -> String {
    digest(&[b"verification.scheduler.resume-after-remove.v2", SUITE.as_bytes()])
}

pub(super) fn qualify(component: &[u8]) -> Result<()> {
    let mut suite = Suite::from_yaml(SUITE)?;
    let removed = suite
        .scenarios
        .iter()
        .find(|s| s.name == "reject create after schedule removed")
        .context("missing removed schedule case")?;
    let resume = suite
        .scenarios
        .iter()
        .find(|s| s.name == "resume a paused schedule")
        .and_then(|s| s.when.as_ref())
        .context("missing successful resume case")?;
    let id = resume
        .get("schedule_id")
        .and_then(|id| id.as_str())
        .context("missing Scheduler identity")?;
    ensure!(
        removed
            .given
            .last()
            .and_then(|v| v.get("schedule_id"))
            .and_then(|v| v.as_str())
            == Some(id),
        "different Scheduler controls"
    );
    suite.scenarios.push(Scenario {
        name: "reject resume after schedule removed".into(),
        given: removed.given.clone(),
        when: None,
        then: None,
        budget: None,
        steps: Some(vec![
            Step {
                when: resume.clone(),
                then: Then::Rejected { rejected: true },
            },
            Step {
                when: resume.clone(),
                then: Then::Error {
                    error: ErrorExpectation::Structured {
                        code: Some("already-terminal".into()),
                        message: None,
                    },
                },
            },
        ]),
    });
    run_suite(component, &suite, OutputFormat::Quiet, Strictness::Strict)
}
