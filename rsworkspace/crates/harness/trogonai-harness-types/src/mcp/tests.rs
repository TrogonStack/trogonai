use super::*;

fn binding() -> McpToolBinding {
    McpToolBinding {
        runtime_generation: 3,
        connection_generation: 7,
        catalog_generation: 11,
        auth_generation: 2,
        authority_id: 41,
        definition_digest: ContentHash::of(b"search(query)"),
    }
}

#[test]
fn a_reconnect_that_readvertises_the_same_action_is_still_the_same_binding() {
    let renewed = McpToolBinding {
        connection_generation: 8,
        catalog_generation: 12,
        auth_generation: 3,
        ..binding()
    };

    assert!(binding().same_definition(renewed));
}

#[test]
fn a_changed_action_authority_or_runtime_is_a_different_binding() {
    let redefined = McpToolBinding {
        definition_digest: ContentHash::of(b"search(query, limit)"),
        ..binding()
    };
    let reauthorized = McpToolBinding {
        authority_id: 42,
        ..binding()
    };
    let restarted = McpToolBinding {
        runtime_generation: 4,
        ..binding()
    };

    assert!(!binding().same_definition(redefined));
    assert!(!binding().same_definition(reauthorized));
    assert!(!binding().same_definition(restarted));
}
