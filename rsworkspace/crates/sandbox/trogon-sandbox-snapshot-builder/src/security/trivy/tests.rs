use super::*;
use crate::security::UnscoredFindings;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn a_report_scores_its_highest_vector() -> TestResult {
    let json = br#"{
        "SchemaVersion": 2,
        "Results": [{
            "Vulnerabilities": [
                { "CVSS": { "first": { "V3Score": 9.8, "V2Score": 4.0 } } },
                { "CVSS": { "second": { "V2Score": 6.5 } }, "cvss_score": 2.0 }
            ]
        }]
    }"#;
    assert!((summarize_cvss(json)?.max_score - 9.8).abs() < f64::EPSILON);
    Ok(())
}

#[test]
fn a_report_without_findings_scores_zero() -> TestResult {
    assert!(
        summarize_cvss(br#"{ "SchemaVersion": 2, "Results": [] }"#)?
            .max_score
            .abs()
            < f64::EPSILON
    );
    Ok(())
}

#[test]
fn a_malformed_report_is_a_parse_error() {
    assert!(matches!(summarize_cvss(b"not json"), Err(TrivyError::Parse(_))));
}

#[test]
fn a_document_that_is_not_a_report_is_refused_rather_than_scored_zero() {
    for body in [&br"{}"[..], br#"{ "Results": [] }"#, br#"{ "error": "scan failed" }"#] {
        assert!(matches!(summarize_cvss(body), Err(TrivyError::Parse(_))));
    }
}

#[tokio::test]
async fn a_gate_that_is_not_required_scans_nothing() -> TestResult {
    let report = scan_path(Path::new("/nonexistent"), 7.0, false, UnscoredFindings::Refuse).await?;
    assert!(report.is_empty());
    Ok(())
}

#[test]
fn a_vulnerability_without_any_score_is_counted_as_unscored() -> TestResult {
    let json = br#"{
        "SchemaVersion": 2,
        "Results": [{
            "Vulnerabilities": [
                { "VulnerabilityID": "CVE-1" },
                { "CVSS": {} },
                { "CVSS": { "nvd": {} } },
                { "CVSS": { "nvd": { "V3Score": 5.0 } } }
            ]
        }]
    }"#;
    let summary = summarize_cvss(json)?;
    assert_eq!(summary.unscored, 3);
    assert!((summary.max_score - 5.0).abs() < f64::EPSILON);
    Ok(())
}

#[test]
fn an_unscored_finding_fails_the_gate_unless_the_operator_allows_it() {
    let summary = CvssSummary {
        max_score: 3.0,
        unscored: 2,
    };
    assert!(matches!(
        enforce_gate(&summary, 7.0, UnscoredFindings::Refuse),
        Err(TrivyError::UnscoredFindings { count: 2 })
    ));
    assert!(enforce_gate(&summary, 7.0, UnscoredFindings::Allow).is_ok());
}

#[test]
fn a_scored_finding_at_the_threshold_fails_even_when_unscored_findings_are_allowed() {
    let summary = CvssSummary {
        max_score: 7.0,
        unscored: 1,
    };
    assert!(matches!(
        enforce_gate(&summary, 7.0, UnscoredFindings::Allow),
        Err(TrivyError::PolicyViolation { .. })
    ));
}

#[test]
fn a_report_with_only_scored_findings_passes_either_way() {
    let summary = CvssSummary {
        max_score: 3.0,
        unscored: 0,
    };
    for unscored in [UnscoredFindings::Refuse, UnscoredFindings::Allow] {
        assert!(enforce_gate(&summary, 7.0, unscored).is_ok());
    }
}
