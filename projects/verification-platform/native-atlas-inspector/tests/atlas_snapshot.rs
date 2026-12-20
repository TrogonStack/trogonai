#[cfg(feature = "native-storage")]
#[path = "support/complete_checkout.rs"]
mod complete_checkout;

#[cfg(feature = "native-storage")]
mod enabled {
    use std::{
        fs,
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
        NamespaceSelection, SnapshotHasher, SnapshotReader, SnapshotScope, attested_bundle,
        attested_signing::SigningKey as BundleSigningKey, entity_content_hash, transcode,
    };
    use trogon_atlas_proto as pb;
    use trogon_atlas_store::key::entity_key;

    const RESPONSE: &str = "trogonatlas.api.v1alpha1.GetSnapshotIdResponse";

    struct Fixture {
        bundle: pb::AttestedModelBundle,
        signer: BundleSigningKey,
        public: String,
        response: pb::GetSnapshotIdResponse,
        manifests: String,
        bundle_padding: usize,
        response_padding: usize,
    }

    fn extra(index: usize) -> String {
        format!(
            "apiVersion: eventmodel.atlas.trogonstack.com/v1alpha1\nkind: Persona\nmetadata: {{namespace: checkout, name: outside-model-{index}, version: 1}}\nspec:\n  title: Outside the exported closure\n  role: observer\n"
        )
    }

    fn entries(text: &str) -> Result<Vec<pb::SnapshotEntry>> {
        let mut entries = manifest::parse_str(text, "full-snapshot-fixture")?
            .iter()
            .map(|document| {
                Ok(pb::SnapshotEntry {
                    key: entity_key(document.kind, &document.id),
                    entity: Some(pb::EntityRef {
                        kind: document.kind as i32,
                        id: Some(document.id.clone()),
                    }),
                    content_hash: entity_content_hash(&document.entity)?.to_hex(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(entries)
    }

    fn response(text: &str) -> Result<pb::GetSnapshotIdResponse> {
        let entries = entries(text)?;
        let mut hasher = SnapshotHasher::new();
        for entry in &entries {
            hasher.insert(entry.key.clone(), entry.content_hash.parse()?)?;
        }
        Ok(pb::GetSnapshotIdResponse {
            snapshot_id: hasher
                .finish(&SnapshotScope::new(
                    SnapshotReader::Everything,
                    NamespaceSelection::Readable,
                ))
                .to_hex(),
            entity_count: entries.len().try_into()?,
            truncated: false,
            entries,
            scope: Some(pb::SnapshotIdScope {
                owner: String::new(),
                namespaces: vec![],
                branch: String::new(),
            }),
            identity_version: trogon_atlas_core::SNAPSHOT_IDENTITY_VERSION,
        })
    }

    impl Fixture {
        fn new() -> Result<Self> {
            let primary = super::complete_checkout::complete_workflow();
            let manifests = format!("{primary}---\n{}", extra(0));
            let response = response(&manifests)?;
            let closure = entries(&primary)?;
            let mut secret = [0; 32];
            getrandom::fill(&mut secret)?;
            let key = SigningKey::from_bytes(&secret);
            let private = key.to_pkcs8_pem(LineEnding::LF)?;
            let signer = BundleSigningKey::from_pkcs8_pem(private.as_str())?;
            let public = key.verifying_key().to_public_key_pem(LineEnding::LF)?;
            let value = json!({
                "format":"trogonatlas.attested-model.v1",
                "scope":{"eventModelId":{"namespace":"checkout","slug":"checkout-model","version":"1"},"lens":{"unrestricted":true}},
                "state":{"mode":"MODE_CURRENT","snapshotId":response.snapshot_id,"snapshotEntityCount":response.entity_count,"closureId":attested_bundle::closure_id(&closure)?.to_hex()},
                "manifests":primary,
                "validation":{"coverage":{"checks":[{"checkId":"model","state":"STATE_COMPLETED"}]},"ruleCatalog":{"digest":attested_bundle::rule_catalog_digest(&[])?.to_hex(),"serverVersion":"synthetic-full-snapshot-fixture"}},
                "completeness":{"state":"STATE_COMPLETE"}
            });
            let mut bundle = attested_bundle::bundle_from_json(&value.to_string())?;
            bundle.entries = closure;
            Ok(Self {
                bundle,
                signer,
                public,
                response,
                manifests,
                bundle_padding: 0,
                response_padding: 0,
            })
        }

        fn refresh_full_view(&mut self) -> Result<()> {
            self.response = response(&self.manifests)?;
            let state = self.bundle.state.as_mut().context("fixture state")?;
            state.snapshot_id = self.response.snapshot_id.clone();
            state.snapshot_entity_count = self.response.entity_count;
            Ok(())
        }

        fn invoke(&mut self, analyze: bool) -> Result<Output> {
            let directory = tempfile::tempdir()?;
            let paths = self.write(directory.path())?;
            let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"));
            command
                .arg("--bundle")
                .arg(&paths[0])
                .arg("--trusted-key")
                .arg(&paths[1])
                .arg("--check-storage-keys")
                .arg("--snapshot")
                .arg(&paths[2])
                .arg("--snapshot-manifests")
                .arg(&paths[3]);
            if analyze {
                command.arg("--analyze");
            }
            command
                .output()
                .context("run compiled full snapshot inspector")
        }

        fn write(&mut self, directory: &std::path::Path) -> Result<[std::path::PathBuf; 4]> {
            fs::create_dir_all(directory)?;
            attested_bundle::seal_signed(&mut self.bundle, &self.signer)?;
            let paths = [
                directory.join("bundle.json"),
                directory.join("issuer.pem"),
                directory.join("snapshot.json"),
                directory.join("snapshot-manifests.yaml"),
            ];
            let mut bundle = attested_bundle::bundle_to_json(&self.bundle)?;
            bundle.push_str(&" ".repeat(self.bundle_padding));
            let mut snapshot = transcode::message_to_json(RESPONSE, &self.response)?;
            snapshot.push_str(&" ".repeat(self.response_padding));
            fs::write(&paths[0], bundle)?;
            fs::write(&paths[1], &self.public)?;
            fs::write(&paths[2], snapshot)?;
            fs::write(&paths[3], &self.manifests)?;
            Ok(paths)
        }
    }

    fn report(output: &Output) -> Result<Value> {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn refused(output: &Output, category: &str) {
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert_eq!(
            output.stderr,
            format!("Atlas inspection failed: {category}\n").as_bytes()
        );
    }

    #[test]
    fn full_view_bodies_bind_the_signed_root_beyond_the_exported_closure() -> Result<()> {
        let mut fixture = Fixture::new()?;
        let result = report(&fixture.invoke(false)?)?;
        assert_eq!(result["schema"], 4);
        assert_eq!(result["snapshot_identity_correspondence"], "checked");
        let snapshot = &result["snapshot_verification"];
        assert_eq!(snapshot["execution"], "executed");
        assert_eq!(snapshot["signed_root_correspondence"], "matched");
        assert_eq!(snapshot["full_body_correspondence"], "checked");
        assert_eq!(snapshot["closure_subset_correspondence"], "checked");
        assert_eq!(snapshot["input_provenance"], "supplied-not-attested");
        assert_eq!(snapshot["live_database"], "not-checked");
        assert_eq!(snapshot["history"], "not-checked");
        assert_eq!(snapshot["system_metadata"], "excluded-by-owner");
        assert_eq!(
            snapshot["response"]["snapshotId"],
            result["state"]["snapshotId"]
        );
        assert_eq!(snapshot["response"]["entityCount"], 12);
        assert_eq!(
            snapshot["body_subjects"]
                .as_array()
                .context("body subjects")?
                .len(),
            12
        );
        assert_eq!(
            result["snapshot_entries"]
                .as_array()
                .context("closure entries")?
                .len(),
            11
        );
        assert_eq!(
            snapshot["manifests_sha256"],
            hex::encode(Sha256::digest(fixture.manifests.as_bytes()))
        );
        assert_eq!(result["mathematical_verification"], false);
        assert_eq!(result["approval"], "none");
        assert_eq!(result["source_correspondence"], "unproved");
        Ok(())
    }

    #[test]
    fn matching_branch_labels_are_retained_without_claiming_database_provenance() -> Result<()> {
        let mut fixture = Fixture::new()?;
        fixture
            .bundle
            .scope
            .as_mut()
            .context("bundle scope")?
            .branch = "candidate".into();
        fixture
            .response
            .scope
            .as_mut()
            .context("snapshot scope")?
            .branch = "candidate".into();
        let result = report(&fixture.invoke(false)?)?;
        assert_eq!(
            result["snapshot_verification"]["response"]["scope"]["branch"],
            "candidate"
        );
        assert_eq!(
            result["snapshot_verification"]["live_database"],
            "not-checked"
        );
        Ok(())
    }

    #[test]
    fn full_view_document_order_does_not_change_native_content_identity() -> Result<()> {
        let mut fixture = Fixture::new()?;
        fixture.manifests = fixture
            .manifests
            .split("---\n")
            .rev()
            .collect::<Vec<_>>()
            .join("---\n");
        let result = report(&fixture.invoke(false)?)?;
        assert_eq!(
            result["snapshot_verification"]["response"]["snapshotId"],
            fixture.response.snapshot_id
        );
        Ok(())
    }

    #[test]
    fn omitted_changed_and_substituted_nonclosure_bodies_are_refused() -> Result<()> {
        for change in 0..4 {
            let mut fixture = Fixture::new()?;
            fixture.manifests = match change {
                0 => fixture.manifests.replace(&format!("---\n{}", extra(0)), ""),
                1 => fixture
                    .manifests
                    .replace("  role: observer", "  role: changed"),
                2 => fixture
                    .manifests
                    .replace("name: outside-model-0", "name: replacement"),
                _ => fixture
                    .manifests
                    .replace("name: outside-model-0", "name: buyer"),
            };
            refused(&fixture.invoke(false)?, "native-full-snapshot-mismatch");
        }
        Ok(())
    }

    #[test]
    fn a_self_consistent_full_view_must_still_include_every_closure_body() -> Result<()> {
        let mut fixture = Fixture::new()?;
        fixture.manifests = fixture
            .manifests
            .split("---\n")
            .skip(1)
            .collect::<Vec<_>>()
            .join("---\n");
        fixture.refresh_full_view()?;
        refused(&fixture.invoke(false)?, "native-full-snapshot-mismatch");
        Ok(())
    }

    #[test]
    fn only_complete_current_unrestricted_snapshot_questions_are_supported() -> Result<()> {
        for change in 0..9 {
            let mut fixture = Fixture::new()?;
            match change {
                0 => fixture.response.identity_version = 1,
                1 => fixture.response.truncated = true,
                2 => fixture.response.scope = None,
                3 => {
                    fixture.response.scope.as_mut().context("scope")?.owner = "owner_sample".into()
                }
                4 => {
                    fixture.response.scope.as_mut().context("scope")?.namespaces =
                        vec!["checkout".into()]
                }
                5 => fixture.response.scope.as_mut().context("scope")?.branch = "other".into(),
                6 => {
                    fixture.bundle.state.as_mut().context("state")?.mode =
                        pb::attested_state::Mode::Historical as i32
                }
                7 => {
                    fixture
                        .bundle
                        .scope
                        .as_mut()
                        .and_then(|s| s.lens.as_mut())
                        .context("lens")?
                        .unrestricted = false
                }
                _ => {
                    fixture.bundle.completeness = Some(pb::AttestedCompleteness {
                        state: pb::attested_completeness::State::Incomplete as i32,
                        reasons: vec![pb::attested_completeness::Reason::ConcurrentWrite as i32],
                    })
                }
            }
            refused(
                &fixture.invoke(false)?,
                "native-full-snapshot-scope-unsupported",
            );
        }
        Ok(())
    }

    #[test]
    fn response_rows_and_signed_root_counts_must_all_correspond() -> Result<()> {
        for change in 0..9 {
            let mut fixture = Fixture::new()?;
            match change {
                0 => fixture.response.entries.reverse(),
                1 => fixture.response.entries[1] = fixture.response.entries[0].clone(),
                2 => fixture.response.entries[0].entity = None,
                3 => fixture.response.entries[0].content_hash = "0".repeat(64),
                4 => fixture.response.entity_count += 1,
                5 => {
                    fixture
                        .bundle
                        .state
                        .as_mut()
                        .context("state")?
                        .snapshot_entity_count += 1
                }
                6 => fixture.bundle.state.as_mut().context("state")?.snapshot_id = "0".repeat(64),
                7 => fixture.response.snapshot_id = "0".repeat(64),
                _ => fixture.response.entries[0].key.push('0'),
            }
            refused(&fixture.invoke(false)?, "native-full-snapshot-mismatch");
        }
        Ok(())
    }

    #[test]
    fn full_view_entity_and_byte_budgets_are_enforced() -> Result<()> {
        let mut boundary = Fixture::new()?;
        for index in 1..1013 {
            boundary.manifests.push_str("---\n");
            boundary.manifests.push_str(&extra(index));
        }
        boundary.refresh_full_view()?;
        let accepted = report(&boundary.invoke(false)?)?;
        assert_eq!(
            accepted["snapshot_verification"]["response"]["entityCount"],
            1024
        );
        let mut fixture = Fixture::new()?;
        for index in 1..1014 {
            fixture.manifests.push_str("---\n");
            fixture.manifests.push_str(&extra(index));
        }
        fixture.refresh_full_view()?;
        refused(&fixture.invoke(false)?, "native-full-snapshot-mismatch");
        let mut fixture = Fixture::new()?;
        fixture.response_padding = 4 * 1024 * 1024 + 1;
        refused(&fixture.invoke(false)?, "input-size");
        let mut fixture = Fixture::new()?;
        fixture.bundle_padding = 3 * 1024 * 1024;
        fixture.response_padding = 3 * 1024 * 1024;
        fixture.manifests.push_str(&" ".repeat(3 * 1024 * 1024));
        refused(&fixture.invoke(false)?, "input-size");
        Ok(())
    }

    #[test]
    fn full_snapshot_files_require_explicit_paired_options() -> Result<()> {
        let mut fixture = Fixture::new()?;
        let directory = tempfile::tempdir()?;
        let paths = fixture.write(directory.path())?;
        for mode in 0..4 {
            let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"));
            command
                .arg("--bundle")
                .arg(&paths[0])
                .arg("--trusted-key")
                .arg(&paths[1]);
            match mode {
                0 => {
                    command
                        .arg("--check-storage-keys")
                        .arg("--snapshot")
                        .arg(&paths[2]);
                }
                1 => {
                    command
                        .arg("--check-storage-keys")
                        .arg("--snapshot-manifests")
                        .arg(&paths[3]);
                }
                2 => {
                    command
                        .arg("--snapshot")
                        .arg(&paths[2])
                        .arg("--snapshot-manifests")
                        .arg(&paths[3]);
                }
                _ => {
                    command
                        .arg("--check-storage-keys")
                        .arg("--snapshot")
                        .arg(&paths[2])
                        .arg("--snapshot")
                        .arg(&paths[2])
                        .arg("--snapshot-manifests")
                        .arg(&paths[3]);
                }
            }
            refused(&command.output()?, "invalid-arguments");
        }
        let output = Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"))
            .arg("--snapshot")
            .arg(&paths[2])
            .output()?;
        refused(&output, "invalid-arguments");
        Ok(())
    }

    #[test]
    fn key_only_inspection_never_claims_full_snapshot_identity() -> Result<()> {
        let mut fixture = Fixture::new()?;
        let directory = tempfile::tempdir()?;
        let paths = fixture.write(directory.path())?;
        let output = Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"))
            .arg("--bundle")
            .arg(&paths[0])
            .arg("--trusted-key")
            .arg(&paths[1])
            .arg("--check-storage-keys")
            .output()?;
        let result = report(&output)?;
        assert_eq!(result["snapshot_identity_correspondence"], "not-checked");
        assert!(result.get("snapshot_verification").is_none());
        Ok(())
    }

    #[test]
    fn exports_actual_native_snapshot_fixture() -> Result<()> {
        let Some(root) = std::env::var_os("TROGON_NATIVE_ATLAS_SNAPSHOT_FIXTURE_DIR") else {
            return Ok(());
        };
        let root = std::path::PathBuf::from(root);
        for analyze in [false, true] {
            if analyze && !cfg!(feature = "native-analysis") {
                continue;
            }
            let mut fixture = Fixture::new()?;
            let directory = if analyze {
                root.join("combined")
            } else {
                root.clone()
            };
            let paths = fixture.write(&directory)?;
            let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"));
            command
                .arg("--bundle")
                .arg(&paths[0])
                .arg("--trusted-key")
                .arg(&paths[1])
                .arg("--snapshot-manifests")
                .arg(&paths[3])
                .arg("--check-storage-keys")
                .arg("--snapshot")
                .arg(&paths[2]);
            if analyze {
                command.arg("--analyze");
            }
            let output = command.output()?;
            let result = report(&output)?;
            assert_eq!(result["snapshot_identity_correspondence"], "checked");
            if analyze {
                assert_eq!(result["native_analysis"]["verdict"], "no-findings");
            }
            fs::write(
                directory.join("snapshot-inspection.json"),
                serde_json::to_vec_pretty(&result)?,
            )?;
        }
        Ok(())
    }
}

#[cfg(not(feature = "native-storage"))]
#[test]
fn full_snapshot_options_refuse_when_storage_support_is_unavailable()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/atlas-native-origin");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"))
        .arg("--bundle")
        .arg(fixture.join("bundle.json"))
        .arg("--trusted-key")
        .arg(fixture.join("issuer.pem"))
        .arg("--check-storage-keys")
        .arg("--snapshot")
        .arg(fixture.join("bundle.json"))
        .arg("--snapshot-manifests")
        .arg(fixture.join("bundle.json"))
        .output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        b"Atlas inspection failed: native-storage-feature-unavailable\n"
    );
    Ok(())
}
