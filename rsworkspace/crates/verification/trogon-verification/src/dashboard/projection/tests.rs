use super::{Cache, Journal, Result, Stored, work};
use std::cell::RefCell;
use trogon_verification::{
    AppendError, Principal, Repository, Service,
    wire::{
        Command, ObjectPin, ProofCommand, ProofRequirement, ProposeClaim, RegisterProject, command::Action,
        proof_command,
    },
};

#[derive(Default)]
struct MemoryJournal(RefCell<Vec<Stored>>);

impl Journal for &MemoryJournal {
    async fn read(&self, _: &str) -> Result<Vec<Stored>> {
        Ok(self.0.borrow().clone())
    }

    async fn append(&self, _: &str, kind: &str, key: &str, head: u64, bytes: Vec<u8>) -> Result<u64, AppendError> {
        let sequence = head + 1;
        self.0.borrow_mut().push(Stored {
            kind: kind.into(),
            key: key.into(),
            sequence,
            bytes,
        });
        Ok(sequence)
    }
}

impl Repository for &MemoryJournal {
    async fn verify_pin(&self, _: &str, _: &ObjectPin) -> Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn repository_work_survives_a_refusal_before_registration() -> Result<()> {
    let store = MemoryJournal::default();
    let service = Service::new(&store);
    let commit = "a".repeat(40);
    let project = format!("repo-{commit}");
    let report = "b".repeat(64);
    let owner = Principal {
        project: &project,
        actor: "operator",
        role: "owner",
    };
    let mut registration = Command {
        project: project.clone(),
        id: "early-registration".into(),
        kind: "project".into(),
        key: "scope".into(),
        expected_version: 1,
        correlation: "repository".into(),
        cause: "register".into(),
        action: Some(Action::RegisterProject(RegisterProject {
            name: project.clone(),
            source_scope: commit,
            policy: "policy".into(),
        })),
        pins: vec![ObjectPin {
            digest: report.clone(),
            generation: "report".into(),
            length: 1,
        }],
    };
    assert_eq!(service.submit(owner, &registration).await?.refusal, "version conflict");
    registration.id = "repo-register".into();
    registration.expected_version = 0;
    assert_eq!(service.submit(owner, &registration).await?.event, "ProjectRegistered");

    let claim = Command {
        id: "propose".into(),
        kind: "claim".into(),
        key: "removal".into(),
        action: Some(Action::Proof(ProofCommand {
            revision: 1,
            action: Some(proof_command::Action::ProposeClaim(ProposeClaim {
                manifest: report.clone(),
                objective: "removal is terminal".into(),
                domain: "one schedule".into(),
                requirements: vec![ProofRequirement {
                    obligation: "removal".into(),
                    task: "work".into(),
                    package: "package".into(),
                    method: "lean".into(),
                    inventory: vec!["removal".into()],
                    controls: vec!["mutation".into()],
                    slots: vec!["primary".into()],
                    allocation: 1,
                    ambiguous: false,
                }],
            })),
        })),
        pins: vec![],
        ..registration
    };
    let author = Principal {
        role: "author",
        ..owner
    };
    assert_eq!(service.submit(author, &claim).await?.event, "ClaimProposed");

    let view = Cache::replay(&project, &(&store).read(&project).await?)?;
    let counts = serde_json::json!({
        "project": project, "report": report, "manifest": "c".repeat(64),
        "requirements": 1, "questions": 0, "proposals": 1
    });
    let work = work::parse(&counts.to_string()).map_err(anyhow::Error::msg)?;
    assert!(work.matches(&project, view.repository_report.as_deref(), &view.claims));
    Ok(())
}
