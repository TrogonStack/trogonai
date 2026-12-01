use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;

use serde::Deserialize;
use tokio::process::Command;
use tracing::warn;

use super::{TrivyError, UnscoredFindings};

/// Scans `scan_input` and returns Trivy's JSON report, or the policy violation when the highest score reaches
/// `cvss_threshold`. A vulnerability without a CVSS score fails the scan unless `unscored` allows it. With
/// `require_pass` unset nothing is scanned and the report is empty.
pub async fn scan_path(
    scan_input: &Path,
    cvss_threshold: f64,
    require_pass: bool,
    unscored: UnscoredFindings,
) -> Result<Vec<u8>, TrivyError> {
    if !require_pass {
        return Ok(Vec::new());
    }

    let output = run_trivy(scan_input).await?;
    enforce_gate(&summarize_cvss(&output)?, cvss_threshold, unscored)?;
    Ok(output)
}

fn enforce_gate(summary: &CvssSummary, cvss_threshold: f64, unscored: UnscoredFindings) -> Result<(), TrivyError> {
    if summary.max_score >= cvss_threshold {
        return Err(TrivyError::PolicyViolation {
            max_score: summary.max_score,
            threshold: cvss_threshold,
        });
    }
    if summary.unscored > 0 && unscored == UnscoredFindings::Refuse {
        return Err(TrivyError::UnscoredFindings {
            count: summary.unscored,
        });
    }
    Ok(())
}

async fn run_trivy(scan_input: &Path) -> Result<Vec<u8>, TrivyError> {
    let mut cmd = Command::new("trivy");
    if scan_input.is_dir() {
        cmd.arg("rootfs").arg(scan_input);
    } else {
        cmd.arg("image").arg("--input").arg(scan_input);
    }
    cmd.arg("--format")
        .arg("json")
        .arg("--scanners")
        .arg("vuln")
        .arg("--quiet");
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let output = cmd.output().await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            TrivyError::NotInstalled
        } else {
            TrivyError::ScanFailed(format!("spawn trivy: {error}"))
        }
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        warn!(%stderr, "trivy scan command failed");
        return Err(TrivyError::ScanFailed(stderr.into_owned()));
    }

    Ok(output.stdout)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TrivyReport {
    /// Trivy stamps every report with its schema version; a document without one is not a report.
    #[serde(rename = "SchemaVersion")]
    _schema_version: u32,
    #[serde(default)]
    results: Vec<TrivyResult>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TrivyResult {
    #[serde(default)]
    vulnerabilities: Vec<TrivyVulnerability>,
}

#[derive(Debug, Deserialize)]
struct TrivyVulnerability {
    #[serde(default, rename = "CVSS")]
    cvss: Option<BTreeMap<String, TrivyCvssVector>>,
    #[serde(default)]
    cvss_score: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct TrivyCvssVector {
    #[serde(default, rename = "V3Score")]
    v3_score: Option<f64>,
    #[serde(default, rename = "V2Score")]
    v2_score: Option<f64>,
}

/// What a Trivy report says about CVSS scores.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CvssSummary {
    /// The highest score found, zero when no vulnerability carries one.
    pub max_score: f64,
    /// How many vulnerabilities carry no CVSS score at all.
    pub unscored: usize,
}

/// Scores a Trivy JSON report: its highest CVSS score and the number of vulnerabilities that have none.
pub fn summarize_cvss(report_bytes: &[u8]) -> Result<CvssSummary, TrivyError> {
    let report: TrivyReport = serde_json::from_slice(report_bytes).map_err(TrivyError::Parse)?;

    let mut max_score = 0.0_f64;
    let mut unscored = 0;
    for result in &report.results {
        for vuln in &result.vulnerabilities {
            let mut scored = false;
            if let Some(score) = vuln.cvss_score {
                max_score = max_score.max(score);
                scored = true;
            }
            if let Some(map) = &vuln.cvss {
                for vector in map.values() {
                    for score in [vector.v3_score, vector.v2_score].into_iter().flatten() {
                        max_score = max_score.max(score);
                        scored = true;
                    }
                }
            }
            if !scored {
                unscored += 1;
            }
        }
    }
    Ok(CvssSummary { max_score, unscored })
}

/// Whether a `trivy` binary runs on this machine.
pub fn trivy_available() -> bool {
    std::process::Command::new("trivy")
        .arg("version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests;
