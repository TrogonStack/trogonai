#![cfg(feature = "native-storage")]

use std::{fs, path::Path, process::Command};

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
use trogon_atlas_store::key::entity_key;

#[cfg(feature = "native-analysis")]
#[path = "support/complete_checkout.rs"]
mod complete_checkout;

fn sources() -> Result<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/atlas-inspect");
    Ok((
        fs::read_to_string(root.join("scenarios.yaml"))?,
        fs::read_to_string(root.join("decision.yaml"))?,
    ))
}

fn signed(
    primary: &str,
    external: &str,
    mutate: impl FnOnce(&mut Value),
) -> Result<(String, String)> {
    let mut secret = [0; 32];
    getrandom::fill(&mut secret)?;
    let key = SigningKey::from_bytes(&secret);
    let private = key.to_pkcs8_pem(LineEnding::LF)?;
    let signer = BundleSigningKey::from_pkcs8_pem(private.as_str())?;
    let public = key.verifying_key().to_public_key_pem(LineEnding::LF)?;
    let mut entries = Vec::new();
    for text in [primary, external] {
        if text.trim().is_empty() {
            continue;
        }
        for document in manifest::parse_str(text, "storage-fixture")? {
            entries.push(json!({
                "key": entity_key(document.kind, &document.id),
                "entity": {"kind": document.kind.as_str_name(), "id": {
                    "namespace": document.id.namespace, "slug": document.id.slug,
                    "version": document.id.version.to_string()
                }},
                "contentHash": entity_content_hash(&document.entity)?.to_hex()
            }));
        }
    }
    let mut value = json!({
        "format":"trogonatlas.attested-model.v1",
        "scope":{"eventModelId":{"namespace":"checkout","slug":"checkout-model","version":"1"},"lens":{"unrestricted":true}},
        "state":{"mode":"MODE_CURRENT","snapshotId":"0".repeat(64),"snapshotEntityCount":entries.len()},
        "manifests":primary,"externalManifests":external,"entries":entries,
        "validation":{"coverage":{"checks":[{"checkId":"model","state":"STATE_COMPLETED"}]},"ruleCatalog":{"digest":attested_bundle::rule_catalog_digest(&[])?.to_hex(),"serverVersion":"synthetic-storage-fixture"}},
        "completeness":{"state":"STATE_COMPLETE"}
    });
    mutate(&mut value);
    value["entries"]
        .as_array_mut()
        .context("fixture entries")?
        .sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
    let mut bundle = attested_bundle::bundle_from_json(&value.to_string())?;
    bundle.state.as_mut().context("fixture state")?.closure_id =
        attested_bundle::closure_id(&bundle.entries)?.to_hex();
    attested_bundle::seal_signed(&mut bundle, &signer)?;
    Ok((attested_bundle::bundle_to_json(&bundle)?, public))
}

fn invoke(bundle: &str, public: &str, options: &[&str]) -> Result<std::process::Output> {
    let directory = tempfile::tempdir()?;
    let bundle_path = directory.path().join("bundle.json");
    let public_path = directory.path().join("issuer.pem");
    fs::write(&bundle_path, bundle)?;
    fs::write(&public_path, public)?;
    Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"))
        .arg("--bundle")
        .arg(bundle_path)
        .arg("--trusted-key")
        .arg(public_path)
        .args(options)
        .output()
        .context("run compiled canonical Atlas storage-key inspector")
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
fn explicit_storage_keys_retain_owner_codec_evidence_in_source_order() -> Result<()> {
    let (primary, external) = sources()?;
    let (bundle, public) = signed(&primary, &external, |_| {})?;
    let result = report(&invoke(&bundle, &public, &["--check-storage-keys"])?)?;
    assert_eq!(result["schema"], 4);
    assert_eq!(result["storage_key_correspondence"], "checked");
    assert_eq!(result["snapshot_entry_correspondence"], "checked");
    assert_eq!(result["snapshot_identity_correspondence"], "not-checked");
    assert_eq!(result["source_correspondence"], "unproved");
    assert_eq!(result["mathematical_verification"], false);
    assert_eq!(result["approval"], "none");
    assert!(result.get("native_analysis").is_none());
    assert_eq!(result["storage_keys"]["execution"], "executed");
    assert_eq!(
        result["storage_keys"]["input_scope"],
        "exported-entries-only"
    );
    assert_eq!(result["storage_keys"]["entries_examined"], 3);
    let subjects = result["storage_keys"]["subjects"]
        .as_array()
        .context("codec subjects")?;
    for (subject, mapping) in subjects
        .iter()
        .zip(result["snapshot_entries"].as_array().unwrap())
    {
        assert_eq!(subject["source_role"], mapping["source_role"]);
        assert_eq!(subject["entity_index"], mapping["entity_index"]);
        assert_eq!(subject["key"], mapping["entry"]["key"]);
        assert_eq!(subject["canonical_key"], subject["key"]);
        assert_eq!(subject["entity"], mapping["entry"]["entity"]);
    }
    assert_eq!(subjects[0]["key"], "event.checkout.cart=2Eopened.2");
    assert_eq!(subjects[1]["key"], "command_slice.checkout.pay.3");
    assert_eq!(subjects[2]["source_role"], "external");
    assert_eq!(subjects[2]["key"], "decision.checkout.cancelled-payment.2");
    Ok(())
}

#[test]
fn key_check_does_not_infer_unrestricted_reader_or_full_snapshot() -> Result<()> {
    let (primary, external) = sources()?;
    let (bundle, public) = signed(&primary, &external, |value| {
        value["scope"]["lens"] = json!({"namespaces":["checkout"]});
        value["state"]["snapshotEntityCount"] = json!(99);
    })?;
    let result = report(&invoke(&bundle, &public, &["--check-storage-keys"])?)?;
    assert_eq!(result["storage_key_correspondence"], "checked");
    assert_eq!(result["snapshot_identity_correspondence"], "not-checked");
    assert_eq!(result["scope"]["lens"]["namespaces"], json!(["checkout"]));
    assert_eq!(result["state"]["snapshotEntityCount"], 99);
    Ok(())
}

#[test]
fn default_inspection_still_retains_opaque_keys_without_codec_authority() -> Result<()> {
    let (primary, external) = sources()?;
    let (bundle, public) = signed(&primary, &external, |value| {
        for (index, entry) in value["entries"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            entry["key"] = json!(format!("opaque.entry.{index}"));
        }
    })?;
    let result = report(&invoke(&bundle, &public, &[])?)?;
    assert_eq!(result["schema"], 2);
    assert_eq!(result["storage_key_correspondence"], "not-checked");
    assert!(result.get("storage_keys").is_none());
    refused(
        &invoke(&bundle, &public, &["--check-storage-keys"])?,
        "native-storage-key-mismatch",
    );
    Ok(())
}

#[test]
fn parsed_aliases_malformed_and_wrong_identity_keys_refuse_without_partial_output() -> Result<()> {
    let (primary, external) = sources()?;
    for key in [
        "command_slice.=63heckout.pay.3",
        "command_slice.checkout.pay.03",
        "command_slice.checkout.pay.invalid",
        "command_slice.checkout.other.3",
        "command_slice.checkout.pay.4",
        "event.checkout.pay.3",
        "",
    ] {
        let (bundle, public) = signed(&primary, &external, |value| {
            let entry = value["entries"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|entry| entry["entity"]["kind"] == "ENTITY_KIND_COMMAND_SLICE")
                .unwrap();
            entry["key"] = json!(key);
        })?;
        refused(
            &invoke(&bundle, &public, &["--check-storage-keys"])?,
            "native-storage-key-mismatch",
        );
    }
    Ok(())
}

#[test]
fn storage_flag_does_not_fall_back_or_accept_duplicate_options() -> Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"))
        .arg("--check-storage-keys")
        .output()?;
    refused(&output, "invalid-arguments");
    let (primary, external) = sources()?;
    let (bundle, public) = signed(&primary, &external, |_| {})?;
    refused(
        &invoke(
            &bundle,
            &public,
            &["--check-storage-keys", "--check-storage-keys"],
        )?,
        "invalid-arguments",
    );
    Ok(())
}

#[cfg(feature = "native-analysis")]
#[test]
fn explicit_storage_and_analysis_flags_preserve_both_actual_owner_results() -> Result<()> {
    let (bundle, public) = signed(&complete_checkout::complete_workflow(), "", |_| {})?;
    for flags in [
        ["--check-storage-keys", "--analyze"],
        ["--analyze", "--check-storage-keys"],
    ] {
        let result = report(&invoke(&bundle, &public, &flags)?)?;
        assert_eq!(result["schema"], 4);
        assert_eq!(result["storage_key_correspondence"], "checked");
        assert_eq!(result["storage_keys"]["entries_examined"], 11);
        assert_eq!(result["native_analysis"]["execution"], "executed");
        assert_eq!(result["native_analysis"]["verdict"], "no-findings");
        assert_eq!(result["native_analysis"]["full_rpc_parity"], false);
        assert_eq!(result["mathematical_verification"], false);
        assert_eq!(result["snapshot_identity_correspondence"], "not-checked");
    }
    let analysis_only = report(&invoke(&bundle, &public, &["--analyze"])?)?;
    assert_eq!(analysis_only["schema"], 3);
    assert!(analysis_only.get("storage_keys").is_none());
    Ok(())
}

fn export_fixture(
    destination: &Path,
    primary: &str,
    external: &str,
    options: &[&str],
) -> Result<()> {
    let (bundle, public) = signed(primary, external, |_| {})?;
    let result = report(&invoke(&bundle, &public, options)?)?;
    fs::create_dir_all(destination)?;
    fs::write(destination.join("bundle.json"), bundle)?;
    fs::write(destination.join("issuer.pem"), public)?;
    fs::write(
        destination.join("storage-inspection.json"),
        serde_json::to_vec_pretty(&result)?,
    )?;
    Ok(())
}

#[test]
fn exports_actual_native_storage_fixture() -> Result<()> {
    let Some(destination) = std::env::var_os("TROGON_NATIVE_ATLAS_STORAGE_FIXTURE_DIR") else {
        return Ok(());
    };
    let root = std::path::PathBuf::from(destination);
    let (primary, external) = sources()?;
    export_fixture(&root, &primary, &external, &["--check-storage-keys"])?;
    #[cfg(feature = "native-analysis")]
    export_fixture(
        &root.join("combined"),
        &complete_checkout::complete_workflow(),
        "",
        &["--check-storage-keys", "--analyze"],
    )?;
    Ok(())
}
