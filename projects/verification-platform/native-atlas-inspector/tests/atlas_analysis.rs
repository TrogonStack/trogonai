#![cfg(feature = "native-analysis")]

use std::{fs, process::Command};

use anyhow::{Context as _, Result};
use ed25519_dalek::{
    SigningKey,
    pkcs8::{EncodePrivateKey, EncodePublicKey, spki::der::pem::LineEnding},
};
use serde_json::{Value, json};
use trogon_atlas_client::manifest;
use trogon_atlas_core::{
    attested_bundle, attested_signing::SigningKey as BundleSigningKey, entity_content_hash,
};

fn document(kind: &str, name: &str, spec: &str) -> String {
    let api = if kind == "Decision" {
        "decision"
    } else {
        "eventmodel"
    };
    format!(
        "apiVersion: {api}.atlas.trogonstack.com/v1alpha1\nkind: {kind}\nmetadata: {{namespace: checkout, name: {name}, version: 1}}\nspec:\n{spec}\n"
    )
}

fn model(members: &str) -> String {
    document(
        "EventModel",
        "checkout-model",
        &format!("  title: Checkout\n  members: {members}"),
    )
}

fn clean_model() -> String {
    format!(
        "{}---\n{}",
        model("[{kind: ENTITY_KIND_PERSONA, id: buyer}]"),
        document("Persona", "buyer", "  title: Buyer\n  role: customer")
    )
}

fn scenario_model(when: &str) -> String {
    format!(
        "{}---\n{}---\n{}---\n{}",
        model(
            "[{kind: ENTITY_KIND_COMMAND_SLICE, id: pay}, {kind: ENTITY_KIND_COMMAND, id: pay-order}, {kind: ENTITY_KIND_COMMAND, id: cancel-order}]"
        ),
        document("Command", "pay-order", "  title: Pay order"),
        document("Command", "cancel-order", "  title: Cancel order"),
        document(
            "CommandSlice",
            "pay",
            &format!(
                "  title: Pay\n  command: pay-order\n  scenarios:\n  - id: refused\n    when: {when}\n    reject: {{reasonCode: REFUSED, doc: Refuse this request}}"
            )
        )
    )
}

fn signed(primary: &str, mutate: impl FnOnce(&mut Value)) -> Result<(String, String)> {
    let mut secret = [0; 32];
    getrandom::fill(&mut secret)?;
    let key = SigningKey::from_bytes(&secret);
    let private = key.to_pkcs8_pem(LineEnding::LF)?;
    let signer = BundleSigningKey::from_pkcs8_pem(private.as_str())?;
    let public = key.verifying_key().to_public_key_pem(LineEnding::LF)?;
    let entries = manifest::parse_str(primary, "analysis-fixture")?
        .iter()
        .enumerate()
        .map(|(index, entity)| Ok(json!({
            "key": format!("synthetic.entry.{index:06}"),
            "entity": {"kind":entity.kind.as_str_name(),"id": {
                "namespace":entity.id.namespace,"slug":entity.id.slug,"version":entity.id.version.to_string()
            }},
            "contentHash":entity_content_hash(&entity.entity)?.to_hex()
        })))
        .collect::<Result<Vec<_>>>()?;
    let mut value = json!({
        "format":"trogonatlas.attested-model.v1",
        "scope": {"eventModelId":{"namespace":"checkout","slug":"checkout-model","version":"1"},"lens":{"unrestricted":true}},
        "state":{"mode":"MODE_CURRENT","snapshotId":"0".repeat(64),"closureId":attested_bundle::closure_id(&[])?.to_hex()},
        "entries":entries,"manifests":primary,
        "validation":{"coverage":{"checks":[{"checkId":"model","state":"STATE_COMPLETED"}]},"ruleCatalog":{"digest":attested_bundle::rule_catalog_digest(&[])?.to_hex(),"serverVersion":"synthetic-analysis-fixture"}},
        "completeness":{"state":"STATE_COMPLETE"}
    });
    mutate(&mut value);
    let mut bundle = attested_bundle::bundle_from_json(&value.to_string())?;
    bundle.state.as_mut().context("fixture state")?.closure_id =
        attested_bundle::closure_id(&bundle.entries)?.to_hex();
    attested_bundle::seal_signed(&mut bundle, &signer)?;
    Ok((attested_bundle::bundle_to_json(&bundle)?, public))
}

fn invoke(
    primary: &str,
    mutate: impl FnOnce(&mut Value),
    analyze: bool,
) -> Result<std::process::Output> {
    let (bundle, public) = signed(primary, mutate)?;
    let directory = tempfile::tempdir()?;
    let bundle_path = directory.path().join("bundle.json");
    let public_path = directory.path().join("issuer.pem");
    fs::write(&bundle_path, bundle)?;
    fs::write(&public_path, public)?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"));
    command
        .args(["--bundle"])
        .arg(bundle_path)
        .arg("--trusted-key")
        .arg(public_path);
    if analyze {
        command.arg("--analyze");
    }
    command
        .output()
        .context("run owner-native offline analysis binary")
}

fn report(output: &std::process::Output) -> Result<Value> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn refused(output: &std::process::Output, category: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        format!("Atlas inspection failed: {category}\n").as_bytes()
    );
}

#[test]
fn explicit_analysis_runs_owner_suites_on_a_valid_nonempty_model() -> Result<()> {
    let result = report(&invoke(&complete_workflow(), |_| {}, true)?)?;
    assert_eq!(result["schema"], 3);
    assert_eq!(result["snapshot_entry_correspondence"], "checked");
    let analysis = &result["native_analysis"];
    assert_eq!(analysis["execution"], "executed");
    assert_eq!(analysis["input_scope"], "exported-closure-only");
    assert_eq!(analysis["type_bindings"], "builtin-only");
    assert_eq!(analysis["full_rpc_parity"], false);
    assert_eq!(analysis["mathematical_verification"], false);
    assert_eq!(analysis["model"], result["scope"]["eventModelId"]);
    assert_eq!(
        analysis["verdict"],
        "no-findings",
        "{}",
        serde_json::to_string_pretty(analysis)?
    );
    assert_eq!(analysis["suites"][1]["subjects_examined"], 2);
    assert!(
        analysis["suites"][1]["subjects"]
            .as_array()
            .context("scenario subjects")?
            .iter()
            .any(|subject| subject["id"]["slug"] == "pay"
                && subject["scenario_ids"] == json!(["paid", "refused"]))
    );
    assert_eq!(analysis["suites"][0]["subjects_examined"], 1);
    assert_eq!(analysis["suites"][0]["findings"], json!([]));
    assert_eq!(result["approval"], "none");
    assert_eq!(result["source_correspondence"], "unproved");
    Ok(())
}

#[test]
fn default_inspection_never_silently_runs_analysis() -> Result<()> {
    let result = report(&invoke(&clean_model(), |_| {}, false)?)?;
    assert_eq!(result["schema"], 2);
    assert!(result.get("native_analysis").is_none());
    Ok(())
}

#[test]
fn authentic_snapshot_with_missing_member_yields_actual_native_findings() -> Result<()> {
    let result = report(&invoke(
        &model("[{kind: ENTITY_KIND_PERSONA, id: absent}]"),
        |_| {},
        true,
    )?)?;
    assert_eq!(result["native_analysis"]["verdict"], "findings");
    let findings = result["native_analysis"]["suites"][0]["findings"]
        .as_array()
        .context("model findings")?;
    let issue = findings
        .iter()
        .find(|issue| issue["code"] == "MEMBER_NOT_FOUND")
        .context("native missing-member finding")?;
    assert_eq!(issue["subject"]["id"]["slug"], "absent");
    assert!(
        !issue["message"]
            .as_str()
            .context("finding message")?
            .is_empty()
    );
    Ok(())
}

#[test]
fn owner_scenario_suite_retains_exact_slice_and_local_scenario_ids() -> Result<()> {
    let result = report(&invoke(&scenario_model("cancel-order"), |_| {}, true)?)?;
    let suite = &result["native_analysis"]["suites"][1];
    assert_eq!(suite["id"], "model-local-scenarios");
    assert_eq!(suite["subjects_examined"], 1);
    assert_eq!(suite["subjects"][0]["kind"], "ENTITY_KIND_COMMAND_SLICE");
    assert_eq!(suite["subjects"][0]["id"]["slug"], "pay");
    assert_eq!(suite["subjects"][0]["scenario_ids"], json!(["refused"]));
    let findings = suite["findings"].as_array().context("scenario findings")?;
    assert!(
        findings
            .iter()
            .any(|issue| issue["code"] == "SCENARIO_COMMAND_MISMATCH"),
        "{findings:?}"
    );
    Ok(())
}

#[test]
fn missing_or_wrong_version_model_refuses_analysis() -> Result<()> {
    for primary in [
        document("Persona", "buyer", "  title: Buyer"),
        clean_model().replacen(
            "name: checkout-model, version: 1",
            "name: checkout-model, version: 2",
            1,
        ),
    ] {
        refused(
            &invoke(&primary, |_| {}, true)?,
            "native-analysis-scope-unsupported",
        );
    }
    Ok(())
}

#[test]
fn restricted_lens_refuses_instead_of_widening_analysis_visibility() -> Result<()> {
    refused(
        &invoke(
            &clean_model(),
            |bundle| bundle["scope"]["lens"] = json!({"namespaces":["checkout"]}),
            true,
        )?,
        "native-analysis-scope-unsupported",
    );
    Ok(())
}

#[test]
fn repeated_model_and_mismatched_entry_refuse_before_analysis() -> Result<()> {
    let repeated = format!("{}---\n{}", clean_model(), model("[]"));
    refused(
        &invoke(&repeated, |_| {}, true)?,
        "native-snapshot-entry-mismatch",
    );
    refused(
        &invoke(
            &clean_model(),
            |bundle| bundle["entries"][0]["contentHash"] = json!("0".repeat(64)),
            true,
        )?,
        "native-snapshot-entry-mismatch",
    );
    Ok(())
}

#[test]
fn nonmember_scenarios_are_not_reported_as_examined() -> Result<()> {
    let primary=scenario_model("pay-order").replace("[{kind: ENTITY_KIND_COMMAND_SLICE, id: pay}, {kind: ENTITY_KIND_COMMAND, id: pay-order}, {kind: ENTITY_KIND_COMMAND, id: cancel-order}]","[{kind: ENTITY_KIND_COMMAND, id: pay-order}, {kind: ENTITY_KIND_COMMAND, id: cancel-order}]");
    let result = report(&invoke(&primary, |_| {}, true)?)?;
    assert_eq!(
        result["native_analysis"]["suites"][1]["subjects_examined"],
        0
    );
    assert_eq!(
        result["native_analysis"]["suites"][1]["subjects"],
        json!([])
    );
    Ok(())
}

#[test]
fn unexpected_analyze_arguments_do_not_fall_back_to_raw_manifest_mode() -> Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"))
        .arg("--analyze")
        .output()?;
    refused(&output, "invalid-arguments");
    Ok(())
}

#[test]
fn exports_actual_native_analysis_fixture() -> Result<()> {
    let Some(destination) = std::env::var_os("TROGON_NATIVE_ATLAS_ANALYSIS_FIXTURE_DIR") else {
        return Ok(());
    };
    let root = std::path::PathBuf::from(destination);
    let valid = complete_workflow();
    let findings = valid.replace(
        "  - id: refused\n    when: pay-order",
        "  - id: refused\n    when: cancel-order",
    );
    for (name, primary, verdict) in [
        ("valid", valid.as_str(), "no-findings"),
        ("findings", findings.as_str(), "findings"),
        ("", findings.as_str(), "findings"),
    ] {
        let (bundle, public) = signed(primary, |_| {})?;
        let directory = root.join(name);
        fs::create_dir_all(&directory)?;
        let bundle_path = directory.join("bundle.json");
        let issuer_path = directory.join("issuer.pem");
        fs::write(&bundle_path, bundle)?;
        fs::write(&issuer_path, public)?;
        let output = Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"))
            .arg("--bundle")
            .arg(bundle_path)
            .arg("--trusted-key")
            .arg(issuer_path)
            .arg("--analyze")
            .output()?;
        let inspection = report(&output)?;
        assert_eq!(
            inspection["native_analysis"]["verdict"],
            verdict,
            "{}",
            serde_json::to_string_pretty(&inspection["native_analysis"])?
        );
        fs::write(
            directory.join("analysis-inspection.json"),
            serde_json::to_vec_pretty(&inspection)?,
        )?;
    }
    Ok(())
}

fn complete_workflow() -> String {
    let members = "[{kind: ENTITY_KIND_COMMAND_SLICE, id: pay}, {kind: ENTITY_KIND_COMMAND, id: pay-order}, {kind: ENTITY_KIND_EVENT, id: payment.requested}, {kind: ENTITY_KIND_SWIMLANE, id: orders}, {kind: ENTITY_KIND_PERSONA, id: buyer}, {kind: ENTITY_KIND_UI, id: checkout-ui}, {kind: ENTITY_KIND_READ_MODEL, id: payments}, {kind: ENTITY_KIND_READ_MODEL_SLICE, id: payment-projection}, {kind: ENTITY_KIND_STORYBOARD, id: checkout-flow}]";
    [
        model(members),
        document("Command", "pay-order", "  title: Pay order\n  swimlane: orders"),
        document("Event", "payment.requested", "  title: Payment requested\n  swimlane: orders"),
        document("Swimlane", "orders", "  title: Orders\n  streamId: orders"),
        document("Persona", "buyer", "  title: Buyer\n  role: customer"),
        document("Ui", "checkout-ui", "  title: Checkout"),
        document("ReadModel", "payments", "  title: Payments\n  sourceEvents: [payment.requested]"),
        document("CommandSlice", "pay", "  title: Pay\n  command: pay-order\n  persona: buyer\n  ui: checkout-ui\n  emittedEvents: [payment.requested]\n  scenarios:\n  - id: paid\n    when: pay-order\n    emit: {events: [payment.requested]}\n  - id: refused\n    when: pay-order\n    reject: {reasonCode: REFUSED, doc: Refuse this request}"),
        document("ReadModelSlice", "payment-projection", "  title: Project payments\n  readModel: payments\n  sourceEvents: [payment.requested]\n  projectionRole: PROJECTION_ROLE_UPSERT\n  scenarios:\n  - id: projected\n    when: [payment.requested]\n    then: payments"),
        document("Storyboard", "checkout-flow", "  title: Checkout flow\n  entry:\n    human: {persona: buyer, ui: checkout-ui}\n    readModel: payments\n  outcome: {events: [payment.requested]}\n  slices: [pay, payment-projection]"),
        document("Decision", "cancelled-payment", "  title: {value: Refuse cancelled payment}\n  status: DECISION_STATUS_ACCEPTED\n  subjects:\n  - connectionId: {value: payment-rule}\n    subject:\n      entity:\n        kind: ENTITY_KIND_COMMAND_SLICE\n        id: {namespace: checkout, slug: pay, version: '1'}\n  options:\n  - optionId: {value: refuse}\n    title: {value: Refuse payment}\n  selectedOption: {value: refuse}\n  rationale: {value: Keep cancellation terminal}"),
    ].join("---\n")
}

#[test]
fn declared_analysis_budgets_refuse_over_limit_entities_members_and_scenarios() -> Result<()> {
    let mut entities = model("[]");
    for index in 0..512 {
        entities.push_str("---\n");
        entities.push_str(&document(
            "Persona",
            &format!("buyer-{index}"),
            "  title: Buyer",
        ));
    }
    refused(
        &invoke(&entities, |_| {}, true)?,
        "native-analysis-scope-unsupported",
    );
    let members = (0..257)
        .map(|i| format!("{{kind: ENTITY_KIND_PERSONA, id: buyer-{i}}}"))
        .collect::<Vec<_>>()
        .join(", ");
    refused(
        &invoke(&model(&format!("[{members}]")), |_| {}, true)?,
        "native-analysis-scope-unsupported",
    );
    let mut slice = String::from("  title: Pay\n  command: pay-order\n  scenarios:\n");
    for index in 0..1025 {
        slice.push_str(&format!("  - id: refused-{index}\n    when: pay-order\n    reject: {{reasonCode: REFUSED, doc: Refuse}}\n"));
    }
    let scenarios = format!(
        "{}---\n{}",
        model("[{kind: ENTITY_KIND_COMMAND_SLICE, id: pay}]"),
        document("CommandSlice", "pay", &slice)
    );
    refused(
        &invoke(&scenarios, |_| {}, true)?,
        "native-analysis-scope-unsupported",
    );
    Ok(())
}
