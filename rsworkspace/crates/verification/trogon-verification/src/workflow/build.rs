use super::{
    Options, Run,
    constants::BUILD,
    input::{Artifact, adapter, digest, read_file},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{io::Write, process::Stdio};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub(super) build_key: String,
    pub(super) builder_key: String,
    pub(super) candidate_digest: String,
    pub(super) candidate_ref: String,
    pub(super) commit: String,
    pub(super) incarnation: String,
    pub(super) plan_ref: String,
    pub(super) policy: String,
    pub(super) project: String,
    pub(super) revision: String,
    pub(super) source: String,
}

impl Request {
    pub(super) fn new(run: &Run<'_>, plan: String) -> Result<Self> {
        let inputs = &run.inputs;
        let proof = &inputs.source.as_ref().context("missing source proof")?.checked;
        let patch = inputs.submission.as_ref().context("missing implementation")?;
        Ok(Self {
            build_key: BUILD.into(),
            builder_key: inputs.trust.as_ref().context("no trusted builder")?.builder.clone(),
            candidate_digest: patch.candidate_digest.clone().context("missing submitted digest")?,
            candidate_ref: patch.candidate_ref.clone().context("missing submitted candidate")?,
            commit: proof.commit.clone().context("missing verified commit")?,
            incarnation: run.store.incarnation(),
            plan_ref: plan,
            policy: inputs.policy.clone(),
            project: run.project.into(),
            revision: inputs.products.revision.clone().context("missing base revision")?,
            source: proof.receipt.clone(),
        })
    }
}

#[derive(Deserialize)]
struct Envelope {
    statement: Statement,
}
#[derive(Deserialize)]
struct Statement {
    request: Request,
    artifact: String,
}

impl Artifact {
    pub fn verify(options: &Options, request: &Request) -> Result<Self> {
        let dir = options.release_dir.as_ref().context("missing release directory")?;
        let output = dir.join("build");
        let mut child = adapter(options, "verify")?
            .arg("--builder-key")
            .arg(dir.join("builder.pub"))
            .arg("--output")
            .arg(&output)
            .args(["--request", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let sent = child
            .stdin
            .take()
            .context("missing build input")?
            .write_all(&serde_json::to_vec(request)?);
        let response = child.wait_with_output()?;
        sent?;
        ensure!(
            response.status.success() && response.stdout.len() <= 32768,
            "build signature or candidate verification failed"
        );
        let envelope: Envelope = serde_json::from_slice(&response.stdout)?;
        let path = output.join("schedules.wasm");
        let component = read_file(&path, 64 << 20)?;
        let artifact = digest(&component);
        ensure!(
            &envelope.statement.request == request && artifact == envelope.statement.artifact,
            "build or artifact changed during inspection"
        );
        let mut provenance = response.stdout;
        if provenance.last() == Some(&b'\n') {
            provenance.pop();
        }
        Ok(Self {
            path,
            component,
            artifact,
            provenance,
        })
    }
}
