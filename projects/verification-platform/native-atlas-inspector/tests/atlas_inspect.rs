use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use anyhow::{Context as _, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/atlas-inspect")
        .join(name)
}

fn run(paths: &[&Path]) -> Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"))
        .args(paths)
        .output()
        .context("run the compiled native Atlas inspector")
}

fn report(paths: &[&Path]) -> Result<Value> {
    let output = run(paths)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn ordered_files_documents_and_repeated_occurrences_remain_native() -> Result<()> {
    let scenarios = fixture("scenarios.yaml");
    let decision = fixture("decision.yaml");
    let result = report(&[&scenarios, &decision, &scenarios])?;
    assert_eq!(result["schema"], 1);
    assert_eq!(
        result["owner_revision"],
        "1b65d3f694d4d68b4152a72921da60752d1e6aed"
    );
    assert_eq!(result["input_kind"], "raw-native-manifests");
    assert_eq!(result["authenticity"], "unattested");
    assert_eq!(result["approval"], "none");
    assert_eq!(result["source_correspondence"], "unproved");
    assert_eq!(result["mathematical_verification"], false);
    let sources = result["sources"].as_array().context("source array")?;
    assert_eq!(sources.len(), 3);
    for (index, source) in sources.iter().enumerate() {
        assert_eq!(source["ordinal"], index + 1);
        assert!(source.get("path").is_none());
    }
    assert_eq!(
        sources[0]["sha256"],
        hex::encode(Sha256::digest(fs::read(&scenarios)?))
    );
    assert_eq!(sources[0]["entities"], sources[2]["entities"]);
    assert_eq!(
        sources[0]["entities"][0]["event"]["id"]["slug"],
        "cart.opened"
    );
    assert_eq!(sources[0]["entities"][0]["event"]["id"]["version"], "2");
    assert_eq!(
        sources[0]["entities"][1]["commandSlice"]["id"]["slug"],
        "pay"
    );
    assert_eq!(
        sources[1]["entities"][0]["decision"]["id"]["slug"],
        "cancelled-payment"
    );
    Ok(())
}

#[test]
fn typed_examples_outcomes_and_any_metadata_keep_authored_order() -> Result<()> {
    let path = fixture("scenarios.yaml");
    let result = report(&[&path])?;
    let scenarios = &result["sources"][0]["entities"][1]["commandSlice"]["scenarios"];
    let paid = &scenarios[0];
    assert_eq!(paid["id"], "paid");
    let givens = paid["given"].as_array().context("ordered given events")?;
    let slugs = givens
        .iter()
        .map(|event| event["event"]["id"]["slug"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        slugs,
        [Some("cart.opened"), Some("item.added"), Some("item.added")]
    );
    assert_eq!(paid["when"]["command"]["id"]["slug"], "pay-order");
    assert_eq!(
        paid["when"]["payload"]["@type"],
        "type.googleapis.com/google.protobuf.Struct"
    );
    assert_eq!(paid["when"]["payload"]["value"]["order_id"], "sample-order");
    assert_eq!(
        paid["emit"]["events"][0]["event"]["id"]["slug"],
        "payment.authorized"
    );
    assert_eq!(
        paid["emit"]["events"][1]["event"]["id"]["slug"],
        "order.paid"
    );
    assert!(paid.get("reject").is_none());
    assert_eq!(
        paid["metadata"][0]["@type"],
        "type.googleapis.com/trogonatlas.annotation.v1alpha1.NoteAnnotation"
    );
    assert_eq!(
        paid["metadata"][0]["text"],
        "Preserve this model observation"
    );
    assert_eq!(scenarios[1]["id"], "refused");
    assert_eq!(scenarios[1]["reject"]["reasonCode"], "ORDER_CANCELLED");
    assert_eq!(scenarios[1]["reject"]["doc"], "The order is cancelled");
    assert!(scenarios[1].get("emit").is_none());
    Ok(())
}

#[test]
fn native_decision_fields_and_status_never_become_approval() -> Result<()> {
    let path = fixture("decision.yaml");
    let result = report(&[&path])?;
    let decision = &result["sources"][0]["entities"][0]["decision"];
    assert_eq!(decision["status"], "DECISION_STATUS_ACCEPTED");
    assert_eq!(decision["supersedes"]["slug"], "cancelled-payment");
    assert_eq!(decision["supersedes"]["version"], "1");
    assert_eq!(
        decision["subjects"][0]["subject"]["entity"]["kind"],
        "ENTITY_KIND_COMMAND_SLICE"
    );
    assert_eq!(
        decision["subjects"][0]["subject"]["entity"]["id"]["version"],
        "3"
    );
    assert_eq!(decision["options"][0]["optionId"]["value"], "refuse");
    assert_eq!(decision["options"][1]["optionId"]["value"], "compensate");
    assert_eq!(decision["selectedOption"]["value"], "refuse");
    assert_eq!(decision["consequences"][0]["kind"], "KIND_BENEFIT");
    assert_eq!(decision["authoredOn"]["value"], "2026-01-02");
    assert_eq!(decision["decidedOn"]["value"], "2026-01-03");
    assert_eq!(decision["decisionMakers"][0]["team"]["id"]["version"], "2");
    assert_eq!(
        decision["relatedDecisions"][0]["decision"]["id"]["version"],
        "4"
    );
    assert_eq!(decision["amends"][0]["decision"]["id"]["version"], "4");
    assert_eq!(
        decision["metadata"][0]["question"],
        "Which production implementation enforces this policy?"
    );
    assert_eq!(result["approval"], "none");
    assert_eq!(result["mathematical_verification"], false);
    let temporary = tempfile::tempdir()?;
    let alternate = temporary.path().join("status.yaml");
    let text = fs::read_to_string(path)?;
    for status in [
        "PROPOSED",
        "REJECTED",
        "WITHDRAWN",
        "SUPERSEDED",
        "DEPRECATED",
    ] {
        let expected = format!("DECISION_STATUS_{status}");
        fs::write(
            &alternate,
            text.replace("DECISION_STATUS_ACCEPTED", &expected),
        )?;
        let report = report(&[&alternate])?;
        assert_eq!(
            report["sources"][0]["entities"][0]["decision"]["status"],
            expected
        );
        assert_eq!(report["approval"], "none");
    }
    Ok(())
}

#[test]
fn unknown_any_after_valid_input_has_generic_error_and_no_partial_stdout() -> Result<()> {
    let valid = fixture("scenarios.yaml");
    let unsupported = fixture("unsupported-any.yaml");
    let output = run(&[&valid, &unsupported])?;
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        b"Atlas inspection failed: unsupported-or-invalid-native-manifest\n"
    );
    Ok(())
}

#[test]
fn oversized_inputs_and_total_input_budget_are_refused_without_output() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let oversized = directory.path().join("oversized.yaml");
    fs::write(&oversized, vec![b' '; (1 << 20) + 1])?;
    let output = run(&[&oversized])?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, b"Atlas inspection failed: input-size\n");
    let padded = directory.path().join("padded.yaml");
    let mut bytes = fs::read(fixture("scenarios.yaml"))?;
    bytes.resize(900_000, b' ');
    fs::write(&padded, bytes)?;
    let output = run(&[&padded, &padded, &padded, &padded, &padded])?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, b"Atlas inspection failed: input-size\n");
    Ok(())
}

#[test]
fn invalid_path_count_and_missing_files_never_echo_paths() -> Result<()> {
    let output = run(&[])?;
    assert_eq!(output.stderr, b"Atlas inspection failed: input-count\n");
    let valid = fixture("scenarios.yaml");
    let paths = vec![valid.as_path(); 33];
    let output = run(&paths)?;
    assert_eq!(output.stderr, b"Atlas inspection failed: input-count\n");
    let directory = tempfile::tempdir()?;
    let missing = directory.path().join("must-not-appear-in-errors.yaml");
    let output = run(&[&valid, &missing])?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, b"Atlas inspection failed: input-file\n");
    Ok(())
}

#[test]
fn empty_or_null_only_inputs_are_not_successful_inspections() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("empty.yaml");
    for bytes in [b"".as_slice(), b"---\nnull\n---\n".as_slice()] {
        fs::write(&path, bytes)?;
        let output = run(&[&path])?;
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert_eq!(
            output.stderr,
            b"Atlas inspection failed: unsupported-or-invalid-native-manifest\n"
        );
    }
    Ok(())
}
