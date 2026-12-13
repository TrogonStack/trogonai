//! Fresh review authority is required before retained evidence can mutate a parent.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "support/child_output_durable.rs"]
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use futures_executor::block_on;
use trogonai_harness_host_native::child_output::durable::{ChildOutputId, HostValidationPolicyId, OutputRegistryError};
use trogonai_harness_types::ContentHash;

use support::{Fixture, git, host, registry, registry_limits};

fn id() -> ChildOutputId {
    ChildOutputId::new("reviewed-integration").unwrap()
}

#[test]
fn fresh_retained_approval_applies_exact_files_without_changing_head_index_or_refs() {
    let fixture = Fixture::new();
    fixture.edit(b"reviewed retained content\n");
    fs::set_permissions(fixture.child.join("shared.txt"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(fixture.child.join("binary.dat"), b"\0reviewed\xfe").unwrap();
    fs::remove_file(fixture.child.join("remove.txt")).unwrap();
    let native = host();
    let captured = fixture.capture(&native);
    let expected_patch = captured.patch().to_vec();
    let before = fixture.parent_state();
    let refs = git(&fixture.parent, &["for-each-ref", "--format=%(refname) %(objectname)"]);
    let registry = registry(&fixture.root.join("evidence"), registry_limits());
    let receipt = block_on(registry.retain(
        id(),
        &captured,
        HostValidationPolicyId::new("reviewed-validation").unwrap(),
    ))
    .unwrap();
    block_on(native.close(&captured)).unwrap();
    drop(captured);
    let retained = block_on(registry.reopen(&id())).unwrap();
    assert_eq!(retained.patch(), expected_patch);
    assert!(matches!(
        block_on(registry.apply(&native, &fixture.parent, &retained, None)),
        Err(OutputRegistryError::AuthorityRequired)
    ));
    assert!(matches!(
        block_on(registry.admit_integration(
            &native,
            &fixture.parent,
            &retained,
            ContentHash::of(b"unreviewed evidence"),
        )),
        Err(OutputRegistryError::AuthorityRequired)
    ));
    let approval =
        block_on(registry.admit_integration(&native, &fixture.parent, &retained, receipt.evidence_digest)).unwrap();
    assert_eq!(fixture.parent_state(), before, "review alone has no parent effects");
    let applied = block_on(registry.apply(&native, &fixture.parent, &retained, Some(&approval)))
        .expect("fresh review of this exact reopened instance admits actual retained integration");
    assert_eq!(applied.output_digest, receipt.patch_digest);
    assert_eq!(
        fs::read(fixture.parent.join("shared.txt")).unwrap(),
        b"reviewed retained content\n"
    );
    assert_eq!(fs::read(fixture.parent.join("binary.dat")).unwrap(), b"\0reviewed\xfe");
    assert!(!fixture.parent.join("remove.txt").exists());
    assert_ne!(
        fs::metadata(fixture.parent.join("shared.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0
    );
    let after = fixture.parent_state();
    assert_eq!(after.0, before.0);
    assert_eq!(after.1, before.1);
    assert_eq!(
        git(&fixture.parent, &["for-each-ref", "--format=%(refname) %(objectname)"]),
        refs
    );
    assert_eq!(
        fs::read(fixture.child.join("shared.txt")).unwrap(),
        b"reviewed retained content\n"
    );
    assert_eq!(block_on(registry.reopen(&id())).unwrap().receipt(), &receipt);
    assert!(matches!(
        block_on(registry.apply(&native, &fixture.parent, &retained, Some(&approval))),
        Err(OutputRegistryError::Conflict)
    ));
    assert_eq!(
        fixture.parent_state(),
        after,
        "a changed preimage cannot authorize replay or rollback"
    );
}

#[test]
fn approval_from_a_previous_reopened_instance_never_authorizes_parent_mutation() {
    let fixture = Fixture::new();
    fixture.edit(b"instance-bound output\n");
    let native = host();
    let captured = fixture.capture(&native);
    let registry = registry(&fixture.root.join("evidence"), registry_limits());
    let receipt = block_on(registry.retain(
        id(),
        &captured,
        HostValidationPolicyId::new("reviewed-validation").unwrap(),
    ))
    .unwrap();
    let first = block_on(registry.reopen(&id())).unwrap();
    let approval =
        block_on(registry.admit_integration(&native, &fixture.parent, &first, receipt.evidence_digest)).unwrap();
    drop(first);
    let second = block_on(registry.reopen(&id())).unwrap();
    let before = fixture.parent_state();
    assert!(matches!(
        block_on(registry.apply(&native, &fixture.parent, &second, Some(&approval))),
        Err(OutputRegistryError::AuthorityRequired)
    ));
    assert_eq!(fixture.parent_state(), before);
}

#[test]
fn tampering_after_fresh_review_refuses_before_any_parent_effect() {
    let fixture = Fixture::new();
    fixture.edit(b"tamper-bound output\n");
    let native = host();
    let captured = fixture.capture(&native);
    let registry = registry(&fixture.root.join("evidence"), registry_limits());
    let receipt = block_on(registry.retain(
        id(),
        &captured,
        HostValidationPolicyId::new("reviewed-validation").unwrap(),
    ))
    .unwrap();
    let retained = block_on(registry.reopen(&id())).unwrap();
    let approval =
        block_on(registry.admit_integration(&native, &fixture.parent, &retained, receipt.evidence_digest)).unwrap();
    let records: Vec<_> = fs::read_dir(fixture.root.join("evidence"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    assert_eq!(records.len(), 1);
    let original = fs::read(&records[0]).unwrap();
    fs::write(&records[0], &original[..original.len() / 2]).unwrap();
    let before = fixture.parent_state();
    assert!(matches!(
        block_on(registry.apply(&native, &fixture.parent, &retained, Some(&approval))),
        Err(OutputRegistryError::InvalidEvidence)
    ));
    assert_eq!(fixture.parent_state(), before);
}
