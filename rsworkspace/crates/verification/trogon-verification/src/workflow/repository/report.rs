use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use ssh_key::PublicKey;

use super::{Options, digest};
use crate::{review, valid_token, workflow::input::read_file};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Check {
    pub id: String,
    pub objective: String,
    pub method: String,
    pub inventory: Vec<String>,
    pub controls: Vec<String>,
    pub digest: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    schema: u32,
    pub commit: String,
    pub tree: String,
    config: String,
    pub checks: Vec<Check>,
}

pub(super) struct Keys {
    pub reviewer: PublicKey,
    pub verifier: PublicKey,
}

impl Keys {
    fn load(trust: &Path) -> Result<Self> {
        ensure!(
            trust.is_absolute() && trust.symlink_metadata()?.is_dir(),
            "expected an absolute trust directory"
        );
        let reviewer = review::public_key(&read_file(&trust.join("reviewer.pub"), 8192)?)?;
        let verifier = review::public_key(&read_file(&trust.join("verifier.pub"), 8192)?)?;
        ensure!(
            reviewer.key_data() != verifier.key_data(),
            "reviewer and verifier must be independent"
        );
        Ok(Self { reviewer, verifier })
    }
}

pub(super) struct Inputs {
    pub report: Report,
    pub bytes: Vec<u8>,
    pub evidence: Vec<Vec<u8>>,
    pub keys: Option<Keys>,
    pub policy: String,
}

fn hexadecimal(s: &str, length: usize) -> bool {
    s.len() == length && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn label(s: &str, limit: usize) -> bool {
    !s.is_empty() && s.trim() == s && !s.contains(char::is_control) && s.len() <= limit
}

impl Report {
    fn validate(&self, project: &str) -> Result<()> {
        let slug = project
            .strip_suffix(&self.commit)
            .and_then(|s| s.strip_suffix('-'))
            .context("project does not match repository commit")?;
        ensure!(
            self.schema == 1
                && hexadecimal(&self.commit, 40)
                && hexadecimal(&self.tree, 40)
                && hexadecimal(&self.config, 64)
                && valid_token(slug)
                && slug.len() <= 44
                && slug.starts_with(|c: char| c.is_ascii_lowercase())
                && !slug.contains('_')
                && !project.starts_with("rehearsal-")
                && slug != "signed-test"
                && (1..=32).contains(&self.checks.len()),
            "invalid repository identity, commit or check count"
        );
        let mut ids = BTreeSet::new();
        let mut evidence = BTreeSet::new();
        for check in &self.checks {
            let mut labels = BTreeSet::new();
            ensure!(
                valid_token(&check.id)
                    && check.id.len() <= 64
                    && ids.insert(&check.id)
                    && matches!(check.method.as_str(), "lean" | "tlc" | "hydro")
                    && label(&check.objective, 1024)
                    && hexadecimal(&check.digest, 64)
                    && evidence.insert(&check.digest)
                    && (1..=64).contains(&check.inventory.len())
                    && (1..=64).contains(&check.controls.len())
                    && check
                        .inventory
                        .iter()
                        .chain(&check.controls)
                        .all(|s| label(s, 256) && labels.insert(s)),
                "invalid or repeated check, evidence, inventory or controls"
            );
        }
        Ok(())
    }
}

impl Inputs {
    pub fn load(project: &str, args: &Options) -> Result<Self> {
        ensure!(
            args.report.is_absolute()
                && valid_token(&args.reviewer)
                && args.reviewer != "operator"
                && !args.reviewer.starts_with('-')
                && !args.reviewer.starts_with("workflow-")
                && !args.reviewer.starts_with("rehearsal-"),
            "supply an absolute report and an independent reviewer"
        );
        let bytes = read_file(&args.report, 2 << 20)?;
        let report: Report = serde_json::from_slice(&bytes).context("invalid repository report")?;
        report.validate(project)?;
        let directory = args
            .report
            .parent()
            .context("missing evidence directory")?
            .join("evidence");
        ensure!(directory.symlink_metadata()?.is_dir(), "invalid evidence directory");
        let mut evidence = Vec::new();
        for check in &report.checks {
            let data = read_file(&directory.join(&check.digest), 2 << 20)?;
            ensure!(digest(&data) == check.digest, "repository check evidence changed");
            evidence.push(data);
        }
        let keys = args.trust.as_deref().map(Keys::load).transpose()?;
        let identities = keys
            .as_ref()
            .map(|keys| -> Result<_> { Ok((digest(&keys.reviewer.to_bytes()?), digest(&keys.verifier.to_bytes()?))) })
            .transpose()?;
        let policy = digest(&serde_json::to_vec(&(
            "trogon.repository.v1",
            project,
            &report.commit,
            digest(&bytes),
            &args.reviewer,
            identities,
        ))?);
        Ok(Self {
            report,
            bytes,
            evidence,
            keys,
            policy,
        })
    }
}
