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
use trogon_atlas_core::{attested_bundle, attested_signing::SigningKey as BundleSigningKey};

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
    let (signer, public) = ephemeral_key()?;
    let value = json!({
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
    let mut bundle = attested_bundle::bundle_from_json(&value.to_string())?;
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
    assert_eq!(result["schema"], 1);
    assert_eq!(
        result["owner_revision"],
        "1b65d3f694d4d68b4152a72921da60752d1e6aed"
    );
    assert_eq!(result["input_kind"], "trusted-native-bundle");
    assert_eq!(result["authenticity"], "authenticated");
    assert_eq!(result["approval"], "none");
    assert_eq!(result["mathematical_verification"], false);
    assert_eq!(result["source_correspondence"], "unproved");
    assert_eq!(result["snapshot_entry_correspondence"], "not-checked");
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
    let (bundle, public) = signed_bundle(&primary, &external)?;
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
