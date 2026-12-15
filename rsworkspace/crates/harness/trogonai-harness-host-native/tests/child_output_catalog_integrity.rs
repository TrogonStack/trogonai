//! Selective catalog loss cannot erase acknowledged retained evidence silently.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "support/child_output_durable.rs"]
mod support;

use std::fs;
use std::num::NonZeroUsize;

use futures_executor::block_on;
use serde_json::Value;
use trogonai_harness_host_native::child_output::durable::{ChildOutputId, HostValidationPolicyId, OutputRegistryError};

use support::{Fixture, host, registry, registry_limits};

fn acknowledged_catalog_with_one_entry_removed() -> (Fixture, ChildOutputId) {
    let fixture = Fixture::new();
    let native = host();
    let store = registry(&fixture.root.join("evidence"), registry_limits());
    let removed = ChildOutputId::new("removed-output").unwrap();
    let survivor = ChildOutputId::new("surviving-output").unwrap();
    let policy = HostValidationPolicyId::new("actual-validation").unwrap();
    fixture.edit(b"first actual retained output\n");
    let first = fixture.capture(&native);
    let first_receipt = block_on(store.retain(removed.clone(), &first, policy.clone())).unwrap();
    fixture.edit(b"second actual retained output\n");
    let second = fixture.capture(&native);
    let second_receipt = block_on(store.retain(survivor.clone(), &second, policy)).unwrap();
    assert_eq!(block_on(store.reopen(&removed)).unwrap().receipt(), &first_receipt);
    assert_eq!(block_on(store.reopen(&survivor)).unwrap().receipt(), &second_receipt);
    let before = block_on(store.list(NonZeroUsize::new(2).unwrap(), None)).unwrap();
    assert_eq!(before.outputs, vec![first_receipt, second_receipt]);
    assert!(before.next.is_none());
    let records: Vec<_> = fs::read_dir(fixture.root.join("evidence"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    assert_eq!(records.len(), 1);
    let mut catalog: Value = serde_json::from_slice(&fs::read(&records[0]).unwrap()).unwrap();
    let entries = catalog["records"].as_array_mut().unwrap();
    assert_eq!(entries.len(), 2);
    let index = entries
        .iter()
        .position(|entry| entry["evidence"]["id"] == removed.as_str())
        .unwrap();
    entries.remove(index);
    // Preserve every other field, including any catalog digest, without recomputation.
    fs::write(&records[0], serde_json::to_vec(&catalog).unwrap()).unwrap();
    (fixture, removed)
}

#[test]
fn selective_entry_deletion_is_invalid_evidence_instead_of_an_unknown_output() {
    let (fixture, removed) = acknowledged_catalog_with_one_entry_removed();
    let before = fixture.parent_state();
    let outcome = block_on(registry(&fixture.root.join("evidence"), registry_limits()).reopen(&removed));
    assert!(
        matches!(outcome, Err(OutputRegistryError::InvalidEvidence)),
        "acknowledged evidence cannot become unknown after selective catalog mutation: {outcome:?}"
    );
    assert_eq!(fixture.parent_state(), before);
}

#[test]
fn selective_entry_deletion_cannot_publish_an_incomplete_successful_inventory() {
    let (fixture, _) = acknowledged_catalog_with_one_entry_removed();
    let before = fixture.parent_state();
    let outcome =
        block_on(registry(&fixture.root.join("evidence"), registry_limits()).list(NonZeroUsize::new(2).unwrap(), None));
    assert!(
        matches!(outcome, Err(OutputRegistryError::InvalidEvidence)),
        "inventory cannot silently omit an acknowledged record after selective catalog mutation: {outcome:?}"
    );
    assert_eq!(fixture.parent_state(), before);
}
