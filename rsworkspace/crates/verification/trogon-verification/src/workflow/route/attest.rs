use super::*;
use crate::{
    Principal, review,
    wire::{
        command::Action, lifecycle_command::Action as Change, proof_command::Action as Proof,
        proof_event::Fact as ProofFact,
    },
};
use ssh_key::{PublicKey, SshSig};

fn reviewed(row: &Decision) -> Result<Action> {
    match fact(row)? {
        Value::Proof(event) => Ok(super::super::proof(
            match event.fact.as_ref().context("missing proof")? {
                ProofFact::ClaimAdmitted(p) => Proof::AdmitClaim(p.clone()),
                ProofFact::ClaimSupportVerified(p) => Proof::RecordSupport(p.clone()),
                ProofFact::ClaimAccepted(p) => Proof::AcceptClaim(p.clone()),
                ProofFact::GuaranteePublished(p) => Proof::PublishGuarantee(p.clone()),
                _ => anyhow::bail!("not a signed proof decision"),
            },
        )),
        Value::Lifecycle(event) => Ok(super::super::lifecycle(
            match event.fact.as_ref().context("missing lifecycle")? {
                Event::DesignApproved(p) => Change::ApproveDesign(p.clone()),
                Event::SourceAccepted(p) => Change::AcceptSource(p.clone()),
                Event::ReleaseApproved(p) => Change::ApproveRelease(p.clone()),
                _ => anyhow::bail!("not a signed release decision"),
            },
        )),
        Value::RouteAuthorized(p) => Ok(Action::AuthorizeRoute(p.clone())),
        _ => anyhow::bail!("unexpected review"),
    }
}

pub(super) async fn signature(store: &JetStreamJournal, policy: &str, key: &PublicKey, row: &Decision) -> Result<()> {
    let actor = Principal {
        project: &row.project,
        actor: &row.actor,
        role: &row.role,
    };
    let (_, objects) = row.pins.split_last().context("missing detached signature")?;
    let cmd = Command {
        project: row.project.clone(),
        id: row.id.clone(),
        kind: row.kind.clone(),
        key: row.key.clone(),
        expected_version: row.expected_version,
        correlation: row.correlation.clone(),
        cause: row.cause.clone(),
        pins: objects.to_vec(),
        action: Some(reviewed(row)?),
    };
    let request = review::Request::new(store, policy, row.previous_sequence, &row.actor, &row.role, cmd);
    let authorized = request.recover(store, key, row).await?;
    ensure!(row.intent == actor.admit(&authorized)?, "changed signed decision");
    Ok(())
}

pub(super) async fn approvals(
    store: &JetStreamJournal,
    history: &History,
    trust: &Trust,
    reviewer: &str,
) -> Result<()> {
    for label in [
        "design-admission",
        "design-check",
        "design-accept",
        "design-publish",
        "approve-design",
        "source-admission",
        "source-check",
        "source-accept",
        "source-publish",
        "accept-source",
        "approve-release",
    ] {
        let row = history.workflow(label)?;
        let verifier = label.ends_with("-check");
        ensure!(
            row.actor == if verifier { "workflow-verifier" } else { reviewer } && (row.role == "verifier") == verifier,
            "unexpected review principal"
        );
        signature(store, &history.state.policy, trust.signer(&row.role), row).await?;
    }
    Ok(())
}

pub(super) struct Build {
    pub tree: String,
    pub component: Vec<u8>,
}

pub(super) async fn build(
    store: &JetStreamJournal,
    history: &History,
    builder: &PublicKey,
    request: &build::Request,
    route: &TargetReceipt,
) -> Result<Build> {
    let row = history.workflow("record-build")?;
    let [artifact, provenance] = &row.pins[..] else {
        anyhow::bail!("missing signed build")
    };
    let Event::BuildRecorded(build) = lifecycle_fact(row)? else {
        anyhow::bail!("missing build decision")
    };
    ensure!(
        artifact.digest == route.artifact_ref
            && artifact.digest == build.artifact_ref
            && provenance.digest == build.provenance_ref
            && provenance.length <= 32768,
        "wrong artifact or provenance"
    );
    let body = object(store, &row.project, provenance).await?;
    let envelope: serde_json::Value = serde_json::from_slice(&body)?;
    let statement = &envelope["statement"];
    let signature = SshSig::from_pem(envelope["signature"].as_str().context("missing builder signature")?)?;
    let namespace = "trogonai.scheduler.build.v1";
    ensure!(
        statement["schema"] == namespace
            && statement["builder"] == "workflow-builder"
            && statement["request"] == serde_json::to_value(request)?
            && statement["request_digest"] == digest(&serde_json::to_vec(request)?)
            && statement["artifact"] == artifact.digest
            && serde_json::to_vec(&envelope)? == body,
        "build does not match approved request"
    );
    builder.verify(namespace, &serde_json::to_vec(statement)?, &signature)?;
    let component = object(store, &row.project, artifact).await?;
    ensure!(component.starts_with(b"\0asm\r\0\x01\0"), "expected a Wasm component");
    Ok(Build {
        tree: statement["tree"].as_str().context("missing build tree")?.to_owned(),
        component,
    })
}
