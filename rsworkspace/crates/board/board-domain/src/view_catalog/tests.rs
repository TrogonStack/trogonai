use super::*;
use trogon_decider::testing::TestCase;

fn spec(name: &str) -> ViewSpec {
    ViewSpec {
        description: None,
        icon: None,
        presentation: None,
        name: name.into(),
        query: "is:open".into(),
        layout: "list".into(),
        filter: Some(serde_json::json!({ "labels": ["bug"] })),
        inbox: Some(Inbox::Assigned),
    }
}

fn view(id: &str, name: &str, revision: u64, created: u64) -> SavedView {
    SavedView {
        created_revision: created,
        pinned: false,
        id: id.into(),
        scope: "personal".into(),
        revision,
        spec: spec(name),
    }
}

fn save(id: &str, name: &str, expected: u64) -> SaveView {
    SaveView {
        catalog: "c1".into(),
        id: id.into(),
        scope: "personal".into(),
        expected,
        spec: spec(name),
    }
}

fn removed(id: &str, revision: u64) -> v1::ViewCatalogEvent {
    v1::ViewCatalogEvent {
        event: Some(ViewCatalogEventCase::Removed(Box::new(v1::ViewRemoved {
            id: id.into(),
            revision,
        }))),
    }
}

fn pins(entries: &[(&str, u64)]) -> v1::ViewCatalogEvent {
    v1::ViewCatalogEvent {
        event: Some(ViewCatalogEventCase::PinsReplaced(Box::new(v1::ViewPinsReplaced {
            pins: pins_to_proto(&entries.iter().map(|(c, i)| ((*c).to_owned(), *i)).collect()),
        }))),
    }
}

fn pin(id: &str, expected: u64, pinned: bool) -> PinView {
    PinView {
        catalog: "c1".into(),
        target: PinTarget::Own {
            id: id.into(),
            expected,
        },
        pinned,
        others: BTreeMap::new(),
    }
}

#[test]
fn saving_a_new_view_advances_the_sequence() {
    TestCase::<SaveView>::new()
        .given_no_history()
        .when(save("bugs", "Bugs", 0))
        .then([saved(&view("bugs", "Bugs", 1, 1))]);
}

#[test]
fn saving_with_a_stale_revision_conflicts() {
    TestCase::<SaveView>::new()
        .given([saved(&view("bugs", "Bugs", 1, 1))])
        .when(save("bugs", "Renamed", 0))
        .then_error(ViewCatalogError::Conflict);
}

#[test]
fn a_replacement_keeps_its_incarnation_and_unset_details() {
    let mut original = view("bugs", "Bugs", 1, 1);
    original.spec.description = Some("Open bugs".into());
    let mut renamed = view("bugs", "Renamed", 2, 1);
    renamed.spec.description = Some("Open bugs".into());
    TestCase::<SaveView>::new()
        .given([saved(&original)])
        .when(save("bugs", "Renamed", 1))
        .then([saved(&renamed)]);
}

#[test]
fn a_full_catalog_rejects_new_views() {
    let history = (1..=VIEW_LIMIT as u64)
        .map(|n| saved(&view(&format!("v{n}"), "V", n, n)))
        .collect::<Vec<_>>();
    TestCase::<SaveView>::new()
        .given(history)
        .when(save("extra", "Extra", 0))
        .then_error(ViewCatalogError::LimitReached);
}

#[test]
fn removing_a_view_advances_the_sequence() {
    TestCase::<RemoveView>::new()
        .given([saved(&view("bugs", "Bugs", 1, 1))])
        .when(RemoveView {
            catalog: "c1".into(),
            id: "bugs".into(),
            expected: 1,
        })
        .then([removed("bugs", 2)]);
}

#[test]
fn removing_a_missing_view_fails() {
    TestCase::<RemoveView>::new()
        .given_no_history()
        .when(RemoveView {
            catalog: "c1".into(),
            id: "bugs".into(),
            expected: 0,
        })
        .then_error(ViewCatalogError::Missing);
}

#[test]
fn duplicating_titles_the_copy_after_its_source() {
    TestCase::<DuplicateView>::new()
        .given([saved(&view("bugs", "Bugs", 1, 1))])
        .when(DuplicateView {
            catalog: "c1".into(),
            source: "bugs".into(),
            expected: 1,
            id: "copy".into(),
            name: String::new(),
        })
        .then([saved(&view("copy", "Copy of Bugs", 2, 2))]);
}

#[test]
fn duplicating_onto_an_existing_view_conflicts() {
    TestCase::<DuplicateView>::new()
        .given([saved(&view("bugs", "Bugs", 1, 1)), saved(&view("copy", "Copy", 2, 2))])
        .when(DuplicateView {
            catalog: "c1".into(),
            source: "bugs".into(),
            expected: 1,
            id: "copy".into(),
            name: "Again".into(),
        })
        .then_error(ViewCatalogError::Conflict);
}

#[test]
fn pinning_drops_pins_of_views_that_no_longer_exist() {
    TestCase::<PinView>::new()
        .given([saved(&view("bugs", "Bugs", 1, 1)), pins(&[("personal/gone", 9)])])
        .when(pin("bugs", 1, true))
        .then([pins(&[("personal/bugs", 1)])]);
}

#[test]
fn pinning_a_pinned_view_is_a_no_op() {
    TestCase::<PinView>::new()
        .given([saved(&view("bugs", "Bugs", 1, 1)), pins(&[("personal/bugs", 1)])])
        .when(pin("bugs", 1, true))
        .then_error(ViewCatalogError::Unchanged);
}

#[test]
fn pinning_a_view_from_another_catalog_keeps_it_live() {
    TestCase::<PinView>::new()
        .given_no_history()
        .when(PinView {
            catalog: "c1".into(),
            target: PinTarget::Other {
                coordinate: "shared/triage".into(),
                incarnation: 4,
            },
            pinned: true,
            others: BTreeMap::from([("shared/triage".to_owned(), 4)]),
        })
        .then([pins(&[("shared/triage", 4)])]);
}

#[test]
fn an_import_lands_only_on_an_empty_stream() {
    let legacy = ViewCatalog {
        pins: BTreeMap::from([("personal/bugs".to_owned(), 1)]),
        sequence: 3,
        views: BTreeMap::from([("bugs".to_owned(), view("bugs", "Bugs", 3, 1))]),
    };
    let imported = v1::ViewCatalogEvent {
        event: Some(ViewCatalogEventCase::Imported(Box::new(v1::ViewCatalogImported {
            catalog: buffa::MessageField::some(catalog_to_proto(&legacy)),
        }))),
    };
    let import = ImportViewCatalog {
        catalog: "c1".into(),
        legacy: legacy.clone(),
    };
    TestCase::<ImportViewCatalog>::new()
        .given_no_history()
        .when(import.clone())
        .then([imported.clone()]);
    TestCase::<ImportViewCatalog>::new()
        .given([saved(&view("other", "Other", 1, 1))])
        .when(import)
        .then_error(ViewCatalogError::AlreadyImported);
    let state = ViewCatalogState::default().evolve(&imported).unwrap();
    assert_eq!(state.catalog(), &legacy);
}

#[test]
fn legacy_json_without_a_created_revision_uses_its_revision() {
    let legacy: ViewCatalog = serde_json::from_value(serde_json::json!({
        "sequence": 2,
        "views": { "bugs": { "id": "bugs", "scope": "personal", "revision": 2, "spec": {
            "name": "Bugs", "query": "", "layout": "list", "filter": null
        } } }
    }))
    .unwrap();
    assert_eq!(legacy.views["bugs"].incarnation(), 2);
}

#[test]
fn snapshot_round_trips_the_catalog() {
    for state in [
        ViewCatalogState::default(),
        ViewCatalogState::default()
            .evolve(&saved(&view("bugs", "Bugs", 1, 1)))
            .unwrap()
            .evolve(&pins(&[("personal/bugs", 1)]))
            .unwrap(),
    ] {
        let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
        let decoded = <ViewCatalogState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();
        assert_eq!(decoded, state);
    }
}
