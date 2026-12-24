use super::*;
use constants::{BUG_ID, PRIORITY_ID, URGENT_ID};

#[test]
fn starter_ids_are_canonical_and_preserve_references() {
    let mut catalog = Catalog::default();
    let events = catalog.starter_definitions().unwrap();
    assert_eq!(events.len(), 7);
    for event in events {
        assert!(valid_definition_id(&event.id));
        catalog.apply(&event).unwrap();
    }
    let definitions = &catalog.entries;
    let DefinitionKind::Field { pinned_types, .. } = &definitions[PRIORITY_ID].kind else {
        panic!("expected priority field");
    };
    assert!(pinned_types.contains(BUG_ID));
    let options: BTreeSet<_> = definitions
        .values()
        .flat_map(Definition::options)
        .map(|o| &o.id)
        .collect();
    assert_eq!(options.len(), 7);
    assert!(options.iter().all(|id| valid_option_id(id)));
    assert!(catalog.starter_definitions().unwrap().is_empty());
}

#[test]
fn catalog_ids_reject_unprefixed_and_wrong_kind_writes() {
    let empty = Catalog::default();
    let mut definition = empty.starter_definitions().unwrap().remove(0).definition.unwrap();
    for id in ["bug", "def_bad", URGENT_ID] {
        definition.id = id.into();
        assert!(empty.edit(id, 0, Some(definition.clone())).is_err());
    }
}

#[test]
fn catalog_ids_reject_noncanonical_options_on_write_and_replay() {
    let mut catalog = Catalog::default();
    for mut event in catalog.starter_definitions().unwrap() {
        if event.id == PRIORITY_ID {
            let definition = event.definition.as_mut().unwrap();
            let DefinitionKind::Field {
                kind: FieldKind::SingleSelect(options),
                ..
            } = &mut definition.kind
            else {
                panic!("expected priority options");
            };
            options[0].id = "p0".into();
            assert!(catalog.edit(PRIORITY_ID, 0, event.definition.clone()).is_err());
            let state = TenantDefinitionsState::from_catalog(&catalog);
            assert!(state.evolve(&v1::TenantDefinitionsEvent::from(&event)).is_err());
            return;
        }
        catalog.apply(&event).unwrap();
    }
    panic!("priority definition missing");
}

#[test]
fn catalog_ids_reject_invalid_snapshot_tombstones() {
    let mut state = TenantDefinitionsState::default();
    state.0.revisions.push(state_v1::RevisionEntry {
        id: "bug".into(),
        revision: 2,
    });
    assert!(state.catalog().is_err());
    state.0.revisions.clear();
    state.0.removed_options.push(state_v1::RemovedOptionsEntry {
        id: PRIORITY_ID.into(),
        option_ids: vec!["p0".into()],
    });
    assert!(state.catalog().is_err());
}
