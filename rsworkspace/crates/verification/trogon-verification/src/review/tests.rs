use super::*;
use crate::{
    now,
    wire::{
        AdmitClaim, ProofCommand, ProofRequirement, ProposeClaim, RegisterProject, command::Action,
        proof_command::Action as Proof,
    },
};
use ssh_key::{HashAlg, LineEnding, PrivateKey, private::Ed25519Keypair};
use trogon_nats::test_support::JetStreamTestServer;

pub(crate) fn signing_key() -> Result<PrivateKey> {
    let mut bytes = [0u8; 32];
    for half in bytes.as_chunks_mut::<16>().0 {
        half.copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    Ok(PrivateKey::new(Ed25519Keypair::from_seed(&bytes).into(), "")?)
}

fn sign(request: &Request, key: &PrivateKey) -> Result<Vec<u8>> {
    let document = request.document()?;
    let signature = key
        .sign(NAMESPACE, HashAlg::Sha512, document.as_bytes())?
        .to_pem(LineEnding::LF)?;
    Ok(serde_json::to_vec(&Signed {
        request: serde_json::from_str(&document)?,
        signature,
    })?)
}

pub(crate) async fn approve(
    store: &JetStreamJournal,
    principal: Principal<'_>,
    key: &PrivateKey,
    document: &str,
) -> Result<Receipt> {
    let signed = sign(&serde_json::from_str(document)?, key)?;
    accept(store, principal, key.public_key(), &signed).await
}

#[tokio::test]
async fn independent_signature_is_bound_to_grant_journal_and_decision() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let store = JetStreamJournal::open(server.client().await, 1).await?;
    let service = Service::new(store.clone());
    let project = "candidate";
    let policy = "separate";
    let principal = Principal {
        project,
        actor: "judge",
        role: "reviewer",
    };
    let command = |id: &str, key: &str, action: Action, version| -> Result<Command> {
        Ok(Command {
            project: project.into(),
            kind: crate::owner(&action)?.0.into(),
            key: key.into(),
            id: id.into(),
            cause: "request".into(),
            correlation: "design".into(),
            action: Some(action),
            expected_version: version,
            pins: vec![],
        })
    };
    let register = command(
        "register",
        "scope",
        Action::RegisterProject(RegisterProject {
            name: project.into(),
            source_scope: "scheduler".into(),
            policy: policy.into(),
        }),
        0,
    )?;
    let proof = |action| {
        Action::Proof(ProofCommand {
            revision: 1,
            action: Some(action),
        })
    };
    let propose = command(
        "propose",
        "design",
        proof(Proof::ProposeClaim(ProposeClaim {
            manifest: "source".into(),
            domain: "schedules".into(),
            objective: "removal".into(),
            requirements: vec![ProofRequirement {
                obligation: "removal".into(),
                task: "test-task".into(),
                package: "test-package".into(),
                method: "lean".into(),
                inventory: vec!["law".into()],
                controls: vec!["mutant".into()],
                slots: vec!["primary".into()],
                allocation: 1,
                ambiguous: false,
            }],
        })),
        0,
    )?;
    for cmd in [register, propose] {
        let role = crate::owner(cmd.action.as_ref().context("action")?)?.1;
        assert!(
            service
                .submit(
                    Principal {
                        project,
                        actor: "operator",
                        role
                    },
                    &cmd
                )
                .await?
                .refusal
                .is_empty()
        );
    }
    let admit = command(
        "admit",
        "design",
        proof(Proof::AdmitClaim(AdmitClaim {
            manifest: "source".into(),
            policy: policy.into(),
            allowance: 1,
            attempts: 1,
            rounds: 1,
            deadline: now()? + 600,
            rationale: "one inspection".into(),
        })),
        1,
    )?;
    let key = signing_key()?;
    let other = signing_key()?;
    let head = store.project_head(project).await?;
    let mut request = Request::new(&store, policy, head, principal.actor, principal.role, admit);
    let signed = sign(&request, &key)?;
    assert!(accept(&store, principal, other.public_key(), &signed).await.is_err());
    assert!(
        accept(
            &store,
            Principal {
                actor: "other",
                ..principal
            },
            key.public_key(),
            &signed
        )
        .await
        .is_err()
    );
    let mut altered: Signed = serde_json::from_slice(&signed)?;
    altered.request.command.id = "changed".into();
    assert!(
        accept(&store, principal, key.public_key(), &serde_json::to_vec(&altered)?)
            .await
            .is_err()
    );
    request.incarnation = "replaced".into();
    assert!(
        accept(&store, principal, key.public_key(), &sign(&request, &key)?)
            .await
            .is_err()
    );
    request.incarnation = store.incarnation();
    request.head = 0;
    assert!(
        accept(&store, principal, key.public_key(), &sign(&request, &key)?)
            .await
            .is_err()
    );
    assert_eq!(store.project_head(project).await?, head);
    let confirmed = accept(&store, principal, key.public_key(), &signed).await?;
    assert!(confirmed.refusal.is_empty(), "{}", confirmed.refusal);
    assert_eq!(confirmed, accept(&store, principal, key.public_key(), &signed).await?);
    assert_eq!(store.read(project).await?.len(), 3);
    Ok(())
}
