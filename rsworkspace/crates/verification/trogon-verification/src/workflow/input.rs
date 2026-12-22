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

pub(super) fn script(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../projects/verification-platform")
        .join(name)
}

pub(super) fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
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
    pub commit: Option<String>,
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
        let output = Command::new("python3")
            .arg("-B")
            .arg(script("evidence.py"))
            .arg("--store")
            .arg(dir)
            .args(["inspect", receipt])
            .output()?;
        ensure!(output.status.success(), "{producer} evidence inspection failed");
        Self::from_report(dir, receipt, producer, output.stdout)
    }

    fn from_report(dir: &Path, receipt: &str, producer: &str, report: Vec<u8>) -> Result<Self> {
        let packet = object(dir, receipt)?;
        let checked: Inspection = serde_json::from_slice(&report)?;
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
            report,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer_digest: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_ref: Option<String>,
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
    fn load(options: &Options, project: &str, resume: Option<&str>) -> Result<(Self, Option<Submission>)> {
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
                products.local
                    && products.provider
                        == if options.rehearsal {
                            "scripted-loopback"
                        } else {
                            "harness"
                        },
                "expected verified local product run"
            );
            ensure!(
                products.project == project && products.rehearsal == options.rehearsal,
                "wrong product project or rehearsal mode"
            );
            ensure!(
                resume.is_none_or(|hash| products.resume_digest == hash),
                "source proof covers different Scheduler bytes"
            );
            ensure!(complete == submission.is_some(), "incomplete product submission");
            if let Some(patch) = &submission {
                ensure!(crate::valid_token(&patch.launch_key), "invalid harness operation");
            }
            return Ok((products, submission));
        }
        ensure!(options.rehearsal, "live projects require verified product inputs");
        let resume = resume.context("missing rehearsal proof")?;
        let scope = Self {
            revision: None,
            issuer_digest: None,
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
            candidate_ref: None,
            candidate_digest: None,
            request_ref: None,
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

pub(super) struct Trust {
    pub builder: String,
    reviewer: ssh_key::PublicKey,
    verifier: ssh_key::PublicKey,
}

impl Trust {
    pub fn independent(&self, key: &ssh_key::PublicKey) -> bool {
        self.reviewer.key_data() != key.key_data() && self.verifier.key_data() != key.key_data()
    }

    pub fn signer(&self, role: &str) -> &ssh_key::PublicKey {
        if role == "verifier" {
            &self.verifier
        } else {
            &self.reviewer
        }
    }

    pub(super) fn load(dir: &Path, products: &Products) -> Result<(Self, String)> {
        let issuer = read_digest(&dir.join("issuer.sha256"))?;
        ensure!(
            products.issuer_digest.as_ref() == Some(&issuer) && products.revision.is_some(),
            "untrusted Atlas issuer or missing base"
        );
        let mut keys = Vec::new();
        let mut hashes = Vec::new();
        for name in ["reviewer.pub", "verifier.pub", "builder.pub"] {
            let data = read_file(&dir.join(name), 8192)?;
            let key = crate::review::public_key(&data)?;
            ensure!(
                !keys.iter().any(|k: &ssh_key::PublicKey| k.key_data() == key.key_data()),
                "reviewer, verifier and builder must have different keys"
            );
            keys.push(key);
            hashes.push(digest(&data));
        }
        let identity = digest(&serde_json::to_vec(&hashes)?);
        Ok((
            Self {
                reviewer: keys.remove(0),
                verifier: keys.remove(0),
                builder: hashes.remove(2),
            },
            identity,
        ))
    }
}

fn read_digest(path: &Path) -> Result<String> {
    let data = read_file(path, 128)?;
    let value = std::str::from_utf8(&data)?.trim();
    ensure!(
        value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit()),
        "expected a SHA-256 digest"
    );
    Ok(value.into())
}

// The proof covers the edited checkout. Keep baseline diagnostics scoped to the operator tree.
pub(super) fn candidate_store(opts: &Options) -> Result<PathBuf> {
    Ok(opts
        .release_dir
        .as_ref()
        .context("missing release directory")?
        .join("candidate-evidence"))
}

pub(super) fn adapter(opts: &Options, action: &str) -> Result<Command> {
    let mut command = Command::new("python3");
    command
        .arg("-B")
        .arg(script("integrations/build.py"))
        .arg(action)
        .arg("--checkout")
        .arg(opts.checkout.as_ref().context("missing candidate checkout")?)
        .arg("--products")
        .arg(opts.products.as_ref().context("missing product state")?)
        .arg("--evidence")
        .arg(candidate_store(opts)?);
    Ok(command)
}

pub(super) struct Artifact {
    pub path: PathBuf,
    pub component: Vec<u8>,
    pub artifact: String,
    pub provenance: Vec<u8>,
}

impl Artifact {
    pub fn rehearsal(options: &Options, p: &Products) -> Result<Self> {
        let path = options.component.clone().context("missing rehearsal component")?;
        let component = read_file(&path, 64 << 20)?;
        let artifact = digest(&component);
        let provenance = serde_json::to_vec(&(
            "operator-supplied-component-v1",
            &p.source_ref,
            &p.resume_digest,
            &artifact,
        ))?;
        Ok(Self {
            path,
            component,
            artifact,
            provenance,
        })
    }
}

pub(super) struct Inputs {
    pub design: Evidence,
    pub source: Option<Evidence>,
    pub products: Products,
    pub submission: Option<Submission>,
    pub rehearsal: Option<Artifact>,
    pub policy: String,
    pub root_digest: Option<String>,
    pub trust: Option<Trust>,
}

impl Inputs {
    pub fn subject(&self) -> &str {
        self.submission
            .as_ref()
            .and_then(|s| s.candidate_ref.as_deref())
            .unwrap_or(&self.products.source_ref)
    }

    pub fn load(options: &Options, project: &str, reviewer: &str) -> Result<Self> {
        ensure!(
            options.root.is_dir(),
            "create a private target directory before registration"
        );
        let root = digest(options.root.canonicalize()?.as_os_str().as_encoded_bytes());
        let design = Evidence::inspect(&options.evidence, &options.design, "scheduler-journal")?;
        let result = if let Some(dir) = &options.release_dir {
            let (products, submission) = Products::load(options, project, None)?;
            let (trust, keys) = Trust::load(dir, &products)?;
            let policy = digest(&serde_json::to_vec(&(
                "scheduler-signed-v2",
                reviewer,
                &root,
                &products,
                &options.design,
                keys,
                crate::target::suite_digest(),
            ))?);
            let source = if let Some(patch) = &submission {
                ensure!(
                    patch.principal_id != reviewer
                        && patch.principal_id != "workflow-verifier"
                        && patch.principal_id != "workflow-builder",
                    "independent role contributed the patch"
                );
                let receipt = dir.join("source.receipt");
                if receipt.try_exists()? {
                    Some(Evidence::candidate(options, &products, patch, &read_digest(&receipt)?)?)
                } else {
                    None
                }
            } else {
                None
            };
            Self {
                design,
                source,
                products,
                submission,
                policy,
                trust: Some(trust),
                root_digest: Some(root),
                rehearsal: None,
            }
        } else {
            let source = Evidence::inspect(
                &options.evidence,
                options.source.as_deref().context("missing source receipt")?,
                "scheduler-proof",
            )?;
            let resume = source
                .checked
                .inputs
                .get(RESUME)
                .context("source receipt omits ResumeSchedule")?;
            let (products, submission) = Products::load(options, project, Some(resume))?;
            ensure!(
                submission
                    .as_ref()
                    .is_none_or(|s| s.principal_id != reviewer && s.candidate_ref.is_none()),
                "invalid rehearsal submission"
            );
            let artifact = Artifact::rehearsal(options, &products)?;
            let policy = digest(&serde_json::to_vec(&(
                "scheduler-workflow-v1",
                reviewer,
                &root,
                &products,
                &options.design,
                &options.source,
                &artifact.artifact,
                crate::target::suite_digest(),
            ))?);
            Self {
                design,
                source: Some(source),
                products,
                submission,
                policy,
                trust: None,
                root_digest: None,
                rehearsal: Some(artifact),
            }
        };
        if let Some(source) = &result.source {
            ensure!(
                source
                    .checked
                    .observation
                    .inventory
                    .iter()
                    .any(|law| law == "removalPreventsResume"),
                "source evidence does not cover removalPreventsResume"
            );
        }
        Ok(result)
    }
}

impl Evidence {
    pub fn candidate(options: &Options, products: &Products, patch: &Submission, receipt: &str) -> Result<Self> {
        let candidate = patch.candidate_digest.as_deref().context("missing candidate digest")?;
        ensure!(
            patch
                .candidate_ref
                .as_ref()
                .is_some_and(|v| v.len() == 64 && v.bytes().all(|c| c.is_ascii_hexdigit()))
                && candidate != products.resume_digest,
            "expected a distinct candidate"
        );
        let output = adapter(options, "inspect")?
            .arg("--revision")
            .arg(products.revision.as_deref().context("missing base")?)
            .args(["--candidate-digest", candidate, "--source", receipt])
            .output()?;
        ensure!(
            output.status.success(),
            "candidate proof did not match committed source"
        );
        let evidence = Self::from_report(&candidate_store(options)?, receipt, "scheduler-proof", output.stdout)?;
        ensure!(
            evidence.checked.commit.is_some() && evidence.checked.inputs.get(RESUME).is_some_and(|d| d == candidate),
            "source receipt omits candidate bytes"
        );
        Ok(evidence)
    }
}
