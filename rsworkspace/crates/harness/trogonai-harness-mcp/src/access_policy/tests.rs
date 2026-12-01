use super::*;

fn captured_view() -> View {
    View {
        runtime_generation: 7,
        owner_id: "session".to_owned(),
        parent_id: "parent".to_owned(),
        features_visible: true,
        servers: vec![ServerIdentity {
            authority_id: 0,
            name: "docs".to_owned(),
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            connection_generation: 2,
            catalog_generation: 3,
            auth_generation: 4,
        }],
        tools: vec![ToolIdentity {
            name: "docs_search".to_owned(),
            server_name: "docs".to_owned(),
        }],
    }
}

#[test]
fn two_views_that_still_agree_admit_the_call() {
    let captured = captured_view();
    let live = captured.clone();
    assert_eq!(authority_generation(&captured), authority_generation(&live));
    assert_eq!(
        authorize(&captured, &live, Target::Tool("docs_search")),
        Decision::Allow
    );
    assert_eq!(authorize(&captured, &live, Target::ToolServer("docs")), Decision::Allow);
    assert_eq!(
        authorize(&captured, &live, Target::FeatureServer("docs")),
        Decision::Allow
    );
}

#[test]
fn a_tool_the_caller_never_saw_is_not_reachable() {
    let captured = captured_view();
    let live = captured.clone();
    assert_eq!(authorize(&captured, &live, Target::Tool("other")), Decision::RejectTool);
}

#[test]
fn a_different_owner_or_parent_ends_the_call() {
    let captured = captured_view();
    let mut live = captured.clone();
    live.owner_id = "somebody-else".to_owned();
    assert_eq!(
        authorize(&captured, &live, Target::Tool("docs_search")),
        Decision::RejectOwner
    );

    let mut live = captured.clone();
    live.parent_id = "somebody-else".to_owned();
    assert_eq!(
        authorize(&captured, &live, Target::Tool("docs_search")),
        Decision::RejectOwner
    );
}

#[test]
fn a_replaced_runtime_ends_the_call() {
    let captured = captured_view();
    let mut live = captured.clone();
    live.runtime_generation += 1;
    assert_eq!(
        authorize(&captured, &live, Target::Tool("docs_search")),
        Decision::RejectRuntimeGeneration
    );
}

#[test]
fn an_authority_that_was_never_established_ends_the_call() {
    let mut captured = captured_view();
    captured.runtime_generation = 0;
    let mut live = captured.clone();
    live.runtime_generation = 0;
    assert_eq!(
        authorize(&captured, &live, Target::Tool("docs_search")),
        Decision::RejectRuntimeGeneration
    );
}

#[test]
fn features_hidden_on_either_side_end_a_feature_call() {
    let captured = captured_view();
    let mut live = captured.clone();
    live.features_visible = false;
    assert_eq!(
        authorize(&captured, &live, Target::FeatureServer("docs")),
        Decision::RejectFeatures
    );

    let mut hidden = captured_view();
    hidden.features_visible = false;
    let live = captured_view();
    assert_eq!(
        authorize(&hidden, &live, Target::FeatureServer("docs")),
        Decision::RejectFeatures
    );
}

#[test]
fn a_reconfigured_server_ends_the_call() {
    let captured = captured_view();
    let mut live = captured.clone();
    live.servers[0].source = ConfigSource::Acp;
    assert_eq!(
        authorize(&captured, &live, Target::FeatureServer("docs")),
        Decision::RejectServer
    );

    let mut live = captured.clone();
    live.servers[0].scope = ConfigScope::AcpSession;
    assert_eq!(
        authorize(&captured, &live, Target::FeatureServer("docs")),
        Decision::RejectServer
    );
}

#[test]
fn a_server_that_is_gone_on_either_side_ends_the_call() {
    let captured = captured_view();
    let mut live = captured.clone();
    live.servers.clear();
    assert_eq!(
        authorize(&captured, &live, Target::ToolServer("docs")),
        Decision::RejectServer
    );

    let mut without = captured_view();
    without.servers.clear();
    let live = captured_view();
    assert_eq!(
        authorize(&without, &live, Target::ToolServer("docs")),
        Decision::RejectServer
    );
}

#[test]
fn every_server_revision_ends_the_call_on_its_own() {
    let captured = captured_view();
    for bump in [
        |server: &mut ServerIdentity| server.connection_generation += 1,
        |server: &mut ServerIdentity| server.catalog_generation += 1,
        |server: &mut ServerIdentity| server.auth_generation += 1,
    ] {
        let mut live = captured.clone();
        bump(&mut live.servers[0]);
        assert_ne!(authority_generation(&captured), authority_generation(&live));
        assert_eq!(
            authorize(&captured, &live, Target::Tool("docs_search")),
            Decision::RejectServerGeneration
        );
    }
}

#[test]
fn a_tool_that_moved_servers_is_no_longer_the_tool_that_was_admitted() {
    let captured = captured_view();
    let mut live = captured.clone();
    live.servers.push(ServerIdentity {
        authority_id: 0,
        name: "other".to_owned(),
        ..captured.servers[0].clone()
    });
    live.tools[0].server_name = "other".to_owned();
    assert_eq!(
        authorize(&captured, &live, Target::Tool("docs_search")),
        Decision::RejectTool
    );
    assert_eq!(
        authorize(&captured, &live, Target::ToolServer("docs")),
        Decision::RejectTool
    );
}

#[test]
fn a_renamed_tool_ends_the_call() {
    let captured = captured_view();
    let mut live = captured.clone();
    live.tools[0].name = "xocs_search".to_owned();
    assert_eq!(
        authorize(&captured, &live, Target::Tool("docs_search")),
        Decision::RejectTool
    );
}

#[test]
fn the_authority_witness_is_never_zero() {
    let view = View {
        runtime_generation: 0,
        owner_id: String::new(),
        parent_id: String::new(),
        features_visible: false,
        servers: Vec::new(),
        tools: Vec::new(),
    };
    assert!(authority_generation(&view).get() > 0);
}

#[test]
fn hidden_features_change_the_authority_witness() {
    let captured = captured_view();
    let mut hidden = captured.clone();
    hidden.features_visible = false;
    assert_ne!(authority_generation(&captured), authority_generation(&hidden));
}
