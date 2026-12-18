use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Options, constants::RESUME};

pub(super) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn script(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../projects/verification-platform")
        .join(name)
}

fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() > 0 && metadata.len() <= limit,
        "invalid input file"
    );
    let data = fs::read(path)?;
    ensure!(data.len() as u64 == metadata.len(), "input size changed");
    Ok(data)
}

fn object(dir: &Path, key: &str) -> Result<Vec<u8>> {
    ensure!(
        key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid evidence digest"
    );
    let bytes = read_file(&dir.join(key), 8 << 20)?;
    ensure!(digest(&bytes) == key, "corrupt producer object");
    Ok(bytes)
}

#[derive(Deserialize)]
pub(super) struct Observation {
    pub inventory: Vec<String>,
    pub controls: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct Inspection {
    pub producer: String,
    pub receipt: String,
    pub observation: Observation,
    inputs: BTreeMap<String, String>,
    changed: Vec<String>,
    output: String,
    artifacts: BTreeMap<String, String>,
}

pub(super) struct Evidence {
    pub checked: Inspection,
    pub objects: Vec<Vec<u8>>,
    pub report: Vec<u8>,
}

impl Evidence {
    pub fn inspect(dir: &Path, receipt: &str, producer: &str) -> Result<Self> {
        let packet = object(dir, receipt)?;
        let output = Command::new("python3")
            .arg("-B")
            .arg(script("evidence.py"))
            .arg("--store")
            .arg(dir)
            .args(["inspect", receipt])
            .output()?;
        ensure!(output.status.success(), "{producer} evidence inspection failed");
        let checked: Inspection = serde_json::from_slice(&output.stdout)?;
        ensure!(
            checked.receipt == receipt && checked.producer == producer,
            "wrong evidence producer or receipt"
        );
        ensure!(
            checked.changed.is_empty(),
            "{producer} inputs changed, collect fresh evidence"
        );
        let mut objects = vec![packet, object(dir, &checked.output)?];
        for key in checked.artifacts.values() {
            objects.push(object(dir, key)?);
        }
        Ok(Self {
            checked,
            objects,
            report: output.stdout,
        })
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Products {
    pub project: String,
    pub rehearsal: bool,
    pub local: bool,
    pub provider: String,
    pub design_ref: String,
    pub base_ref: String,
    pub profile_ref: String,
    pub source_ref: String,
    pub resume_digest: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Submission {
    pub issue_ref: String,
    pub link_ref: String,
    pub board_task_id: String,
    pub epoch: u64,
    pub principal_id: String,
    pub claim_ref: String,
    pub launch_key: String,
    pub completion_ref: String,
    pub patch_ref: String,
    pub run_ref: String,
    pub controls_ref: String,
}

#[derive(Deserialize)]
struct Readback {
    #[serde(flatten)]
    products: Products,
    complete: bool,
    #[serde(flatten)]
    submission: Option<Submission>,
}

impl Products {
    fn load(options: &Options, project: &str, resume: &str) -> Result<(Self, Option<Submission>)> {
        if let Some(state) = &options.products {
            let output = Command::new("python3")
                .arg("-B")
                .arg(script("integrations/products.py"))
                .args(["inspect", "--until", "design", "--state"])
                .arg(state)
                .output()?;
            ensure!(output.status.success(), "product evidence inspection failed");
            let Readback {
                products,
                complete,
                submission,
            } = serde_json::from_slice(&output.stdout)?;
            ensure!(
                products.local && products.provider == "scripted-loopback",
                "expected verified local product run"
            );
            ensure!(
                products.project == project && products.rehearsal == options.rehearsal,
                "wrong product project or rehearsal mode"
            );
            ensure!(
                products.resume_digest == resume,
                "source proof covers different Scheduler bytes"
            );
            ensure!(complete == submission.is_some(), "incomplete product submission");
            if let Some(patch) = &submission {
                ensure!(crate::valid_token(&patch.launch_key), "invalid harness operation");
            }
            return Ok((products, submission));
        }
        ensure!(options.rehearsal, "live projects require verified product inputs");
        let scope = Self {
            project: project.into(),
            rehearsal: true,
            local: true,
            provider: "rehearsal-fixture".into(),
            design_ref: format!("rehearsal-design-{}", options.design),
            base_ref: "rehearsal-base".into(),
            profile_ref: "rehearsal-sandbox".into(),
            source_ref: format!("rehearsal-source-{resume}"),
            resume_digest: resume.into(),
        };
        let patch = Submission {
            issue_ref: "rehearsal-issue".into(),
            link_ref: "rehearsal-board-link".into(),
            board_task_id: "rehearsal-task".into(),
            epoch: 1,
            principal_id: "rehearsal-developer".into(),
            claim_ref: "rehearsal-lease".into(),
            launch_key: "rehearsal-launch".into(),
            completion_ref: "rehearsal-completion".into(),
            patch_ref: "rehearsal-patch".into(),
            run_ref: "rehearsal-harness".into(),
            controls_ref: "rehearsal-controls".into(),
        };
        Ok((scope, Some(patch)))
    }
}

pub(super) struct Inputs {
    pub design: Evidence,
    pub source: Evidence,
    pub products: Products,
    pub submission: Option<Submission>,
    pub component: Vec<u8>,
    pub artifact: String,
    pub policy: String,
}

impl Inputs {
    pub fn load(options: &Options, project: &str, reviewer: &str) -> Result<Self> {
        ensure!(
            options.root.is_dir(),
            "create a private target directory before registration"
        );
        let root = options.root.canonicalize()?;
        let design = Evidence::inspect(&options.evidence, &options.design, "scheduler-journal")?;
        let source = Evidence::inspect(&options.evidence, &options.source, "scheduler-proof")?;
        let resume = source
            .checked
            .inputs
            .get(RESUME)
            .context("source receipt omits ResumeSchedule")?;
        ensure!(
            source
                .checked
                .observation
                .inventory
                .iter()
                .any(|law| law == "removalPreventsResume"),
            "source evidence does not cover removalPreventsResume"
        );
        let (products, submission) = Products::load(options, project, resume)?;
        ensure!(
            submission.as_ref().is_none_or(|s| s.principal_id != reviewer),
            "reviewer contributed the patch"
        );
        let component = read_file(&options.component, 64 << 20)?;
        let artifact = digest(&component);
        let policy = digest(&serde_json::to_vec(&(
            "scheduler-workflow-v1",
            reviewer,
            digest(root.as_os_str().as_encoded_bytes()),
            &products,
            &options.design,
            &options.source,
            &artifact,
            crate::target::suite_digest(),
        ))?);
        Ok(Self {
            design,
            source,
            products,
            submission,
            component,
            artifact,
            policy,
        })
    }
}
