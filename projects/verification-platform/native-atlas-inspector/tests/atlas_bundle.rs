use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use anyhow::{Context as _, Result};
use ed25519_dalek::{
    SigningKey,
    pkcs8::{EncodePrivateKey, EncodePublicKey, spki::der::pem::LineEnding},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trogon_atlas_client::manifest;
use trogon_atlas_core::{
    attested_bundle, attested_signing::SigningKey as BundleSigningKey, entity_content_hash,
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/atlas-inspect")
        .join(name)
}

fn ephemeral_key() -> Result<(BundleSigningKey, String)> {
    let mut secret = [0; 32];
    getrandom::fill(&mut secret)?;
    let key = SigningKey::from_bytes(&secret);
    let private_pem = key.to_pkcs8_pem(LineEnding::LF)?;
    let signer = BundleSigningKey::from_pkcs8_pem(private_pem.as_str())?;
    let public_pem = key.verifying_key().to_public_key_pem(LineEnding::LF)?;
    Ok((signer, public_pem))
}

fn signed_bundle(primary: &str, external: &str) -> Result<(String, String)> {
    signed_bundle_with_mutation(primary, external, |_| {})
}

fn signed_bundle_with_mutation(
    primary: &str,
    external: &str,
    mutate: impl FnOnce(&mut Value),
) -> Result<(String, String)> {
    let (signer, public) = ephemeral_key()?;
    let mut entries = Vec::new();
    for text in [primary, external] {
        if text.trim().is_empty() {
            continue;
        }
        for document in manifest::parse_str(text, "synthetic-fixture")? {
            entries.push(json!({
                "key": format!("synthetic.entry.{:06}", entries.len()),
                "entity": {
                    "kind": document.kind.as_str_name(),
                    "id": {
                        "namespace": document.id.namespace,
                        "slug": document.id.slug,
                        "version": document.id.version.to_string()
                    }
                },
                "contentHash": entity_content_hash(&document.entity)?.to_hex()
            }));
        }
    }
    let mut value = json!({
        "format": "trogonatlas.attested-model.v1",
        "scope": {
            "eventModelId": {"namespace":"checkout", "slug":"checkout-model", "version":"1"},
            "lens": {"unrestricted":true}
        },
        "state": {
            "mode": "MODE_CURRENT",
            "snapshotId": "0".repeat(64),
            "closureId": attested_bundle::closure_id(&[])?.to_hex()
        },
        "entries": entries,
        "manifests": primary,
        "externalManifests": external,
        "validation": {
            "coverage": {"checks":[{"checkId":"model", "state":"STATE_COMPLETED"}]},
            "ruleCatalog": {
                "digest": attested_bundle::rule_catalog_digest(&[])?.to_hex(),
                "serverVersion":"synthetic-test-fixture"
            }
        },
        "completeness": {"state":"STATE_COMPLETE"}
    });
    mutate(&mut value);
    let mut bundle = attested_bundle::bundle_from_json(&value.to_string())?;
    let closure_id = attested_bundle::closure_id(&bundle.entries)?.to_hex();
    bundle.state.as_mut().context("fixture state")?.closure_id = closure_id;
    attested_bundle::seal_signed(&mut bundle, &signer)?;
    Ok((attested_bundle::bundle_to_json(&bundle)?, public))
}

fn invoke(bundle: &Path, public: &Path) -> Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"))
        .arg("--bundle")
        .arg(bundle)
        .arg("--trusted-key")
        .arg(public)
        .output()
        .context("run compiled trusted Atlas bundle inspector")
}

fn write_public_fixture(root: &Path, bundle: &str, public: &str) -> Result<(PathBuf, PathBuf)> {
    let bundle_path = root.join("bundle.json");
    let public_path = root.join("issuer.pem");
    fs::write(&bundle_path, bundle)?;
    fs::write(&public_path, public)?;
    Ok((bundle_path, public_path))
}

fn assert_refused(output: &Output, category: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        format!("Atlas inspection failed: {category}\n").as_bytes()
    );
}

#[test]
fn trusted_bundle_preserves_native_roles_fields_and_authority_boundaries() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    let external = fs::read_to_string(fixture("decision.yaml"))?;
    let (bundle, public) = signed_bundle(&primary, &external)?;
    let directory = tempfile::tempdir()?;
    let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
    let output = invoke(&bundle_path, &public_path)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["schema"], 2);
    assert_eq!(
        result["owner_revision"],
        "1b65d3f694d4d68b4152a72921da60752d1e6aed"
    );
    assert_eq!(result["input_kind"], "trusted-native-bundle");
    assert_eq!(result["authenticity"], "authenticated");
    assert_eq!(result["approval"], "none");
    assert_eq!(result["mathematical_verification"], false);
    assert_eq!(result["source_correspondence"], "unproved");
    assert_eq!(result["snapshot_entry_correspondence"], "checked");
    assert_eq!(result["snapshot_identity_correspondence"], "not-checked");
    assert_eq!(result["storage_key_correspondence"], "not-checked");
    let correspondence = result["snapshot_entries"]
        .as_array()
        .context("snapshot entries")?;
    assert_eq!(correspondence.len(), 3);
    for (index, role, entity_index, kind, slug, version) in [
        (0, "primary", 0, "ENTITY_KIND_EVENT", "cart.opened", "2"),
        (1, "primary", 1, "ENTITY_KIND_COMMAND_SLICE", "pay", "3"),
        (
            2,
            "external",
            0,
            "ENTITY_KIND_DECISION",
            "cancelled-payment",
            "2",
        ),
    ] {
        let row = &correspondence[index];
        assert_eq!(row["source_role"], role);
        assert_eq!(row["entity_index"], entity_index);
        assert_eq!(row["entry"]["entity"]["kind"], kind);
        assert_eq!(row["entry"]["entity"]["id"]["namespace"], "checkout");
        assert_eq!(row["entry"]["entity"]["id"]["slug"], slug);
        assert_eq!(row["entry"]["entity"]["id"]["version"], version);
        assert_eq!(row["entity_content_hash"], row["entry"]["contentHash"]);
    }
    assert_eq!(
        result["owner_verification"]["authenticity"],
        "authenticated"
    );
    assert_eq!(result["owner_verification"]["complete"], true);
    assert_eq!(result["scope"]["eventModelId"]["slug"], "checkout-model");
    assert_eq!(result["state"]["mode"], "MODE_CURRENT");
    let sources = result["sources"]
        .as_array()
        .context("native bundle sources")?;
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0]["role"], "primary");
    assert_eq!(sources[1]["role"], "external");
    assert_eq!(
        sources[0]["sha256"],
        hex::encode(Sha256::digest(primary.as_bytes()))
    );
    assert_eq!(
        sources[1]["sha256"],
        hex::encode(Sha256::digest(external.as_bytes()))
    );
    let scenario = &sources[0]["entities"][1]["commandSlice"]["scenarios"][0];
    assert_eq!(scenario["given"][0]["event"]["id"]["slug"], "cart.opened");
    assert_eq!(scenario["given"][1], scenario["given"][2]);
    assert_eq!(
        scenario["when"]["payload"]["@type"],
        "type.googleapis.com/google.protobuf.Struct"
    );
    assert_eq!(
        scenario["emit"]["events"][0]["event"]["id"]["slug"],
        "payment.authorized"
    );
    assert_eq!(
        scenario["emit"]["events"][1]["event"]["id"]["slug"],
        "order.paid"
    );
    assert_eq!(
        scenario["metadata"][0]["text"],
        "Preserve this model observation"
    );
    assert_eq!(
        sources[0]["entities"][1]["commandSlice"]["scenarios"][1]["reject"]["reasonCode"],
        "ORDER_CANCELLED"
    );
    let decision = &sources[1]["entities"][0]["decision"];
    assert_eq!(decision["status"], "DECISION_STATUS_ACCEPTED");
    assert_eq!(
        decision["subjects"][0]["subject"]["entity"]["id"]["slug"],
        "pay"
    );
    assert_eq!(decision["options"][0]["optionId"]["value"], "refuse");
    assert_eq!(decision["options"][1]["optionId"]["value"], "compensate");
    assert_eq!(decision["selectedOption"]["value"], "refuse");
    assert_eq!(
        decision["metadata"][0]["question"],
        "Which production implementation enforces this policy?"
    );
    if let Some(destination) = env::var_os("TROGON_NATIVE_ATLAS_PUBLIC_FIXTURE_DIR") {
        let destination = PathBuf::from(destination);
        fs::create_dir_all(&destination)?;
        for (name, bytes) in [
            ("bundle.json", bundle.as_bytes()),
            ("issuer.pem", public.as_bytes()),
            ("report.json", output.stdout.as_slice()),
        ] {
            let path = destination.join(name);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)?;
            std::io::Write::write_all(&mut file, bytes)?;
        }
    }
    Ok(())
}

#[test]
fn wrong_issuer_or_modified_signed_content_has_no_partial_success() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    let external = fs::read_to_string(fixture("decision.yaml"))?;
    let (bundle, public) = signed_bundle(&primary, &external)?;
    let directory = tempfile::tempdir()?;
    let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
    let (_, wrong_public) = ephemeral_key()?;
    fs::write(&public_path, wrong_public)?;
    assert_refused(
        &invoke(&bundle_path, &public_path)?,
        "untrusted-or-invalid-native-bundle",
    );
    fs::write(&public_path, public)?;
    fs::write(
        &bundle_path,
        bundle.replace("Cart opened", "Changed signed title"),
    )?;
    assert_refused(
        &invoke(&bundle_path, &public_path)?,
        "untrusted-or-invalid-native-bundle",
    );
    Ok(())
}

#[test]
fn empty_external_text_is_retained_as_an_explicit_empty_role() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    let (bundle, public) = signed_bundle(&primary, "")?;
    let directory = tempfile::tempdir()?;
    let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
    let output = invoke(&bundle_path, &public_path)?;
    assert!(output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["sources"][1]["role"], "external");
    assert_eq!(result["sources"][1]["entities"], json!([]));
    assert_eq!(
        result["sources"][1]["sha256"],
        hex::encode(Sha256::digest([]))
    );
    Ok(())
}

#[test]
fn authenticated_but_unsupported_external_data_is_not_dropped() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    let external = fs::read_to_string(fixture("unsupported-any.yaml"))?;
    let (bundle, public) = signed_bundle_with_mutation(&primary, "", |value| {
        value["externalManifests"] = Value::String(external);
    })?;
    let directory = tempfile::tempdir()?;
    let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
    assert_refused(
        &invoke(&bundle_path, &public_path)?,
        "unsupported-or-invalid-native-manifest",
    );
    Ok(())
}

#[test]
fn bundle_and_public_key_read_limits_and_required_trust_are_explicit() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let bundle_path = directory.path().join("bundle.json");
    let public_path = directory.path().join("issuer.pem");
    fs::write(&bundle_path, vec![b' '; (4 << 20) + 1])?;
    fs::write(&public_path, b"invalid-public-key")?;
    assert_refused(&invoke(&bundle_path, &public_path)?, "input-size");
    fs::write(&bundle_path, b"{}")?;
    fs::write(&public_path, vec![b' '; (4 << 10) + 1])?;
    assert_refused(&invoke(&bundle_path, &public_path)?, "input-size");
    let output = Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"))
        .arg("--bundle")
        .arg(&bundle_path)
        .output()?;
    assert_refused(&output, "invalid-arguments");
    Ok(())
}

#[test]
fn authenticated_entries_must_cover_native_entities_without_extras() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    let external = fs::read_to_string(fixture("decision.yaml"))?;
    for extra in [false, true] {
        let (bundle, public) = signed_bundle_with_mutation(&primary, &external, |value| {
            let entries = value["entries"].as_array_mut().unwrap();
            if extra {
                let mut entry = entries[0].clone();
                entry["key"] = json!("synthetic.entry.999999");
                entry["entity"]["id"]["slug"] = json!("absent-manifest");
                entries.push(entry);
            } else {
                entries.remove(0);
            }
        })?;
        let directory = tempfile::tempdir()?;
        let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
        assert_refused(
            &invoke(&bundle_path, &public_path)?,
            "native-snapshot-entry-mismatch",
        );
    }
    Ok(())
}

#[test]
fn authenticated_entry_identity_and_owner_content_hash_must_match() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    for mismatch in ["hash", "version", "kind"] {
        let (bundle, public) = signed_bundle_with_mutation(&primary, "", |value| match mismatch {
            "hash" => value["entries"][0]["contentHash"] = json!("0".repeat(64)),
            "version" => value["entries"][0]["entity"]["id"]["version"] = json!("999"),
            _ => value["entries"][0]["entity"]["kind"] = json!("ENTITY_KIND_COMMAND"),
        })?;
        let directory = tempfile::tempdir()?;
        let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
        assert_refused(
            &invoke(&bundle_path, &public_path)?,
            "native-snapshot-entry-mismatch",
        );
    }
    Ok(())
}

#[test]
fn duplicate_entry_identities_are_refused_despite_distinct_sorted_keys() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    let (bundle, public) = signed_bundle_with_mutation(&primary, "", |value| {
        let entries = value["entries"].as_array_mut().unwrap();
        let mut duplicate = entries[0].clone();
        duplicate["key"] = json!("synthetic.entry.999999");
        entries.push(duplicate);
    })?;
    let directory = tempfile::tempdir()?;
    let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
    assert_refused(
        &invoke(&bundle_path, &public_path)?,
        "native-snapshot-entry-mismatch",
    );
    Ok(())
}

#[test]
fn native_identity_cannot_occur_twice_within_or_across_source_roles() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    for across_roles in [false, true] {
        let (bundle, public) = signed_bundle_with_mutation(&primary, "", |value| {
            if across_roles {
                value["externalManifests"] = json!(primary);
            } else {
                value["manifests"] = json!(format!("{primary}\n---\n{primary}"));
            }
        })?;
        let directory = tempfile::tempdir()?;
        let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
        assert_refused(
            &invoke(&bundle_path, &public_path)?,
            "native-snapshot-entry-mismatch",
        );
    }
    Ok(())
}

#[test]
fn entry_requires_complete_owner_identity() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    for missing_id in [false, true] {
        let (bundle, public) = signed_bundle_with_mutation(&primary, "", |value| {
            if missing_id {
                value["entries"][0]["entity"]
                    .as_object_mut()
                    .unwrap()
                    .remove("id");
            } else {
                value["entries"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("entity");
            }
        })?;
        let directory = tempfile::tempdir()?;
        let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
        assert_refused(
            &invoke(&bundle_path, &public_path)?,
            "native-snapshot-entry-mismatch",
        );
    }
    Ok(())
}

#[test]
fn authenticated_changed_entity_cannot_reuse_prior_snapshot_content_hash() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    let (bundle, public) = signed_bundle_with_mutation(&primary, "", |value| {
        value["manifests"] = json!(primary.replace("Cart opened", "A distinct model title"));
    })?;
    let directory = tempfile::tempdir()?;
    let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
    assert_refused(
        &invoke(&bundle_path, &public_path)?,
        "native-snapshot-entry-mismatch",
    );
    Ok(())
}

#[test]
fn duplicate_snapshot_keys_fail_the_owner_consistency_check() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    let (bundle, _) = signed_bundle(&primary, "")?;
    let (signer, replacement_public) = ephemeral_key()?;
    let mut value: Value = serde_json::from_str(&bundle)?;
    value["entries"][1]["key"] = value["entries"][0]["key"].clone();
    let mut changed = attested_bundle::bundle_from_json(&value.to_string())?;
    attested_bundle::seal_signed(&mut changed, &signer)?;
    let changed = attested_bundle::bundle_to_json(&changed)?;
    let directory = tempfile::tempdir()?;
    let (bundle_path, public_path) =
        write_public_fixture(directory.path(), &changed, &replacement_public)?;
    assert_refused(
        &invoke(&bundle_path, &public_path)?,
        "untrusted-or-invalid-native-bundle",
    );
    Ok(())
}

#[test]
fn correspondence_joins_owner_identities_independently_of_document_order() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    let external = fs::read_to_string(fixture("decision.yaml"))?;
    let (bundle, public) = signed_bundle_with_mutation(&primary, &external, |value| {
        let entries = value["entries"].as_array_mut().unwrap();
        entries.reverse();
        for (index, entry) in entries.iter_mut().enumerate() {
            entry["key"] = json!(format!("synthetic.entry.{index:06}"));
        }
    })?;
    let directory = tempfile::tempdir()?;
    let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
    let output = invoke(&bundle_path, &public_path)?;
    assert!(output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["snapshot_entries"][0]["source_role"], "primary");
    assert_eq!(result["snapshot_entries"][0]["entity_index"], 0);
    assert_eq!(
        result["snapshot_entries"][0]["entry"]["key"],
        "synthetic.entry.000002"
    );
    assert_eq!(result["snapshot_entries"][2]["source_role"], "external");
    assert_eq!(
        result["snapshot_entries"][2]["entry"]["key"],
        "synthetic.entry.000000"
    );
    Ok(())
}

#[test]
fn owner_valid_opaque_snapshot_keys_are_retained_without_local_key_policy() -> Result<()> {
    let primary = fs::read_to_string(fixture("scenarios.yaml"))?;
    let external = fs::read_to_string(fixture("decision.yaml"))?;
    let opaque_keys = [String::new(), "line\nbreak".to_owned(), "z".repeat(4097)];
    let (bundle, public) = signed_bundle_with_mutation(&primary, &external, |value| {
        for (entry, key) in value["entries"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .zip(&opaque_keys)
        {
            entry["key"] = json!(key);
        }
    })?;
    let directory = tempfile::tempdir()?;
    let (bundle_path, public_path) = write_public_fixture(directory.path(), &bundle, &public)?;
    let output = invoke(&bundle_path, &public_path)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    let rows = result["snapshot_entries"]
        .as_array()
        .context("owner snapshot entries")?;
    assert!(rows[0]["entry"].get("key").is_none());
    assert_eq!(rows[1]["entry"]["key"], opaque_keys[1]);
    assert_eq!(rows[2]["entry"]["key"], opaque_keys[2]);
    assert_eq!(
        result["owner_verification"]["authenticity"],
        "authenticated"
    );
    assert_eq!(result["snapshot_entry_correspondence"], "checked");
    assert_eq!(result["storage_key_correspondence"], "not-checked");
    Ok(())
}
