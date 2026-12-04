use serde_json::{Value, json};

use super::{AnchorKind, Dialect, Limits, Resolver, ResolverError, same_object};

const fn limits() -> Limits {
    Limits {
        max_depth: 64,
        max_nodes: 1024,
        max_uri_bytes: 64 * 1024,
    }
}

fn index(schema: &Value, dialect: Dialect) -> Resolver<'_> {
    Resolver::new(schema, dialect, limits()).expect("the schema indexes")
}

#[test]
fn anchors_are_scoped_to_resources_and_identifiers_resolve_by_rfc_3986() {
    let schema = json!({
        "$id": "https://example.test/schemas/root.json",
        "$anchor": "value",
        "$defs": {
            "inner": {"$id": "nested/inner.json", "$anchor": "value", "type": "integer"},
            "other": {"$id": "nested/dir/other.json", "$ref": "../inner.json#value"}
        }
    });
    let resolver = index(&schema, Dialect::Draft202012);

    let other = resolver
        .resolve(0, "nested/dir/other.json")
        .expect("the nested resource is registered");
    let inner = resolver
        .resolve(other.resource_index, "../inner.json#value")
        .expect("the relative reference walks back up");
    assert_eq!(inner.anchor_kind, Some(AnchorKind::Static));
    assert_eq!(inner.schema.get("type"), Some(&json!("integer")));

    let root_anchor = resolver.resolve(0, "#value").expect("the root anchor is its own");
    assert!(!same_object(root_anchor.schema, inner.schema));
}

#[test]
fn an_unregistered_document_is_refused_rather_than_fetched() {
    let schema = json!({"$id": "https://example.test/root"});
    let resolver = index(&schema, Dialect::Draft202012);
    assert_eq!(
        resolver.resolve(0, "https://example.test/external"),
        Err(ResolverError::ExternalReference)
    );
}

#[test]
fn an_empty_fragment_names_the_resource_itself() {
    let schema = json!({"$id": "https://example.test/root", "type": "object"});
    let resolver = index(&schema, Dialect::Draft202012);
    for reference in ["#", "", "https://example.test/root"] {
        let resolved = resolver.resolve(0, reference).expect("the root resolves");
        assert!(same_object(resolved.schema, &schema));
        assert_eq!(resolved.anchor_kind, None);
    }
}

#[test]
fn a_pointer_walks_objects_arrays_and_its_own_escapes() {
    let schema = json!({
        "$defs": {
            "a/b": {"type": "string"},
            "c~d": {"type": "number"}
        },
        "allOf": [{"type": "null"}, {"type": "boolean"}]
    });
    let resolver = index(&schema, Dialect::Draft202012);
    let slashed = resolver.resolve(0, "#/$defs/a~1b").expect("the escape decodes");
    assert_eq!(slashed.schema.get("type"), Some(&json!("string")));
    let tilde = resolver.resolve(0, "#/$defs/c~0d").expect("the escape decodes");
    assert_eq!(tilde.schema.get("type"), Some(&json!("number")));
    let percent = resolver
        .resolve(0, "#/$defs/a%7E1b")
        .expect("percent decoding runs before escape decoding");
    assert!(same_object(percent.schema, slashed.schema));
    let second = resolver.resolve(0, "#/allOf/1").expect("the index resolves");
    assert_eq!(second.schema.get("type"), Some(&json!("boolean")));

    assert_eq!(
        resolver.resolve(0, "#/allOf/2"),
        Err(ResolverError::UnresolvedReference)
    );
    assert_eq!(
        resolver.resolve(0, "#/allOf/01"),
        Err(ResolverError::UnresolvedReference)
    );
    assert_eq!(
        resolver.resolve(0, "#/$defs/missing"),
        Err(ResolverError::UnresolvedReference)
    );
    assert_eq!(
        resolver.resolve(0, "#/$defs/a~2b"),
        Err(ResolverError::UnresolvedReference)
    );
    assert_eq!(
        resolver.resolve(0, "#/$defs/a%zzb"),
        Err(ResolverError::UnresolvedReference)
    );
}

#[test]
fn a_dynamic_anchor_is_found_by_name_within_its_resource() {
    let schema = json!({
        "$id": "https://example.test/root",
        "$dynamicAnchor": "node",
        "$defs": {"leaf": {"$id": "leaf.json", "$dynamicAnchor": "node"}}
    });
    let resolver = index(&schema, Dialect::Draft202012);
    let leaf = resolver.resolve(0, "leaf.json").expect("the child resource exists");
    let root_node = resolver.dynamic_anchor(0, "node").expect("the root declares one");
    let leaf_node = resolver
        .dynamic_anchor(leaf.resource_index, "node")
        .expect("the leaf declares one");
    assert!(same_object(root_node, &schema));
    assert!(!same_object(root_node, leaf_node));
    assert!(resolver.dynamic_anchor(0, "absent").is_none());
}

#[test]
fn draft_seven_reads_a_plain_name_identifier_as_an_anchor() {
    let schema = json!({
        "$id": "https://example.test/root.json",
        "definitions": {"named": {"$id": "#name", "type": "integer"}}
    });
    let resolver = index(&schema, Dialect::Draft7);
    let named = resolver.resolve(0, "#name").expect("the plain name is an anchor");
    assert_eq!(named.anchor_kind, Some(AnchorKind::Static));
    assert_eq!(named.anchor_name, Some("name"));
    assert_eq!(named.resource_index, 0);
    assert_eq!(named.schema.get("type"), Some(&json!("integer")));
}

#[test]
fn draft_seven_lets_a_reference_sibling_suppress_an_identifier() {
    let schema = json!({
        "$id": "https://example.test/root.json",
        "definitions": {
            "borrowed": {"$id": "https://example.test/other.json", "$ref": "#/definitions/plain"},
            "plain": {"type": "string"}
        }
    });
    let resolver = index(&schema, Dialect::Draft7);
    assert_eq!(
        resolver.resolve(0, "https://example.test/other.json"),
        Err(ResolverError::ExternalReference)
    );
    let borrowed = &schema["definitions"]["borrowed"];
    assert_eq!(resolver.enter_resource(borrowed, 0), Ok(0));
}

#[test]
fn entering_a_resource_follows_the_identifier_that_established_it() {
    let schema = json!({
        "$id": "https://example.test/root.json",
        "$defs": {"inner": {"$id": "inner.json", "type": "integer"}}
    });
    let resolver = index(&schema, Dialect::Draft202012);
    let inner = &schema["$defs"]["inner"];
    assert_eq!(resolver.enter_resource(inner, 0), Ok(1));
    assert_eq!(resolver.enter_resource(&schema["$defs"], 0), Ok(0));
    assert_eq!(resolver.root_resource(), 0);

    let stranger = json!({"$id": "https://example.test/unindexed.json"});
    assert_eq!(resolver.enter_resource(&stranger, 0), Err(ResolverError::InvalidSchema));
}

#[test]
fn two_resources_may_not_claim_one_uri_and_two_anchors_may_not_share_a_name() {
    let duplicate_resource = json!({
        "$id": "https://example.test/root.json",
        "$defs": {
            "one": {"$id": "same.json"},
            "two": {"$id": "same.json"}
        }
    });
    assert_eq!(
        Resolver::new(&duplicate_resource, Dialect::Draft202012, limits()).err(),
        Some(ResolverError::InvalidSchema)
    );

    let duplicate_anchor = json!({
        "$anchor": "value",
        "$defs": {"one": {"$anchor": "value"}}
    });
    assert_eq!(
        Resolver::new(&duplicate_anchor, Dialect::Draft202012, limits()).err(),
        Some(ResolverError::InvalidSchema)
    );

    let bad_anchor = json!({"$anchor": "1nope"});
    assert_eq!(
        Resolver::new(&bad_anchor, Dialect::Draft202012, limits()).err(),
        Some(ResolverError::InvalidSchema)
    );
}

#[test]
fn indexing_stops_at_every_ceiling() {
    let nested = json!({"$defs": {"a": {"$defs": {"b": {"$defs": {"c": {}}}}}}});
    assert_eq!(
        Resolver::new(
            &nested,
            Dialect::Draft202012,
            Limits {
                max_depth: 2,
                ..limits()
            }
        )
        .err(),
        Some(ResolverError::LimitExceeded)
    );
    assert_eq!(
        Resolver::new(
            &nested,
            Dialect::Draft202012,
            Limits {
                max_nodes: 3,
                ..limits()
            }
        )
        .err(),
        Some(ResolverError::LimitExceeded)
    );

    let schema = json!({"$id": "https://example.test/root"});
    let resolver = index(&schema, Dialect::Draft202012);
    assert_eq!(
        resolver.resolve(0, &"x".repeat(limits().max_uri_bytes + 1)),
        Err(ResolverError::LimitExceeded)
    );

    let long = json!({"allOf": [{"$anchor": "deep"}]});
    let resolver = index(&long, Dialect::Draft202012);
    assert_eq!(
        resolver.resolve(0, "#/allOf/0/$anchor"),
        Ok(super::Resolved {
            schema: &long["allOf"][0]["$anchor"],
            resource_index: 0,
            anchor_kind: None,
            anchor_name: None,
        })
    );
}

#[test]
fn a_reference_from_an_unknown_resource_is_not_a_reference() {
    let schema = json!({"$id": "https://example.test/root"});
    let resolver = index(&schema, Dialect::Draft202012);
    assert_eq!(resolver.resolve(9, "#"), Err(ResolverError::InvalidSchema));
}

#[test]
fn a_boolean_schema_is_still_a_schema_worth_indexing() {
    let schema = json!({"$id": "https://example.test/root", "items": true});
    let resolver = index(&schema, Dialect::Draft202012);
    let items = resolver.resolve(0, "#/items").expect("the pointer resolves");
    assert_eq!(items.schema, &Value::Bool(true));
}
