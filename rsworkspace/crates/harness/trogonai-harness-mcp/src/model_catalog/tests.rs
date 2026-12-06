use super::*;

fn snapshot(inputs: &[(&str, Availability, Option<usize>)]) -> Snapshot {
    Snapshot {
        servers: inputs
            .iter()
            .map(|&(name, availability, tool_count)| ServerSummary {
                name: name.to_owned(),
                availability,
                tool_count,
            })
            .collect(),
    }
}

#[test]
fn availability_follows_canonical_connection_authentication_and_deferred_state() {
    let cases = [
        (
            ConnectionState::Ready,
            AuthenticationState::None,
            false,
            Availability::Ready,
        ),
        (
            ConnectionState::Connecting,
            AuthenticationState::None,
            false,
            Availability::Discovering,
        ),
        (
            ConnectionState::Disconnected,
            AuthenticationState::None,
            true,
            Availability::AvailableOnDemand,
        ),
        (
            ConnectionState::Failed,
            AuthenticationState::Required,
            false,
            Availability::AuthenticationRequired,
        ),
        (
            ConnectionState::Disconnected,
            AuthenticationState::Required,
            false,
            Availability::AuthenticationRequired,
        ),
        (
            ConnectionState::Ready,
            AuthenticationState::Required,
            false,
            Availability::AuthenticationRequired,
        ),
        (
            ConnectionState::Disabled,
            AuthenticationState::None,
            false,
            Availability::Disabled,
        ),
        (
            ConnectionState::Disabled,
            AuthenticationState::Required,
            false,
            Availability::Disabled,
        ),
        (
            ConnectionState::Failed,
            AuthenticationState::None,
            false,
            Availability::Failed,
        ),
        (
            ConnectionState::Disconnected,
            AuthenticationState::None,
            false,
            Availability::Unavailable,
        ),
    ];
    for (connection, authentication, deferred_for_ask, expected) in cases {
        assert_eq!(
            classify_availability(connection, authentication, deferred_for_ask),
            expected
        );
    }
}

#[test]
fn render_exposes_sorted_server_summaries_without_tool_metadata() {
    let snapshot = snapshot(&[
        ("zeta", Availability::AuthenticationRequired, None),
        ("alpha", Availability::Ready, Some(2)),
    ]);

    let section = render(&snapshot);

    assert_eq!(
        section.text,
        concat!(
            "Configured MCP servers visible to this model turn are listed below.\n",
            "A listed server is not a reason to use MCP. Use capability_search only when the task clearly needs a capability not already available locally. Pass the task and an optional exact server name. Call tools advertised after search directly. Use mcp_select_tool when a relevant result is not yet callable. Use returned identities and refine the query when needed.\n",
            "<mcp_servers>\n",
            "  <server name=\"alpha\" state=\"ready\" tools=\"2\" />\n",
            "  <server name=\"zeta\" state=\"authentication_required\" />\n",
            "</mcp_servers>\n",
        )
    );
    assert_eq!(section.notice, None);
}

#[test]
fn render_encodes_names_and_bounds_omissions_without_revealing_omitted_aliases() {
    let snapshot = snapshot(&[
        ("alpha", Availability::Ready, Some(1)),
        ("bravo", Availability::Ready, Some(2)),
        ("hidden<&\"", Availability::Failed, None),
    ]);

    let section = render_with_limit(&snapshot, 280);

    assert!(section.text.len() <= 280);
    let notice = section.notice.expect("a bounded catalog says what it hid");
    assert!(notice.contains("omitted 3 MCP servers"));
    assert!(!notice.contains("hidden"));
    assert!(!section.text.contains("hidden<&\""));
}

#[test]
fn render_explicitly_reports_an_empty_catalog() {
    let section = render(&Snapshot::default());

    assert!(section.text.contains("<none />"));
    assert_eq!(section.notice, None);
}

#[test]
fn a_session_that_never_had_a_server_is_not_told_about_mcp() {
    let mut baseline = AvailabilityBaseline::default();
    let empty = Snapshot::default();

    assert!(!baseline.tells_about(&empty, false));
    assert_eq!(baseline.observe(&empty), None);
    assert!(!baseline.tells_about(&empty, false));
    assert!(
        baseline.tells_about(&empty, true),
        "a configured server the snapshot cannot see yet still counts"
    );
}

#[test]
fn a_session_whose_servers_are_gone_is_still_told_they_are_gone() {
    let mut baseline = AvailabilityBaseline::default();
    let present = snapshot(&[("docs", Availability::Ready, Some(2))]);
    assert!(baseline.tells_about(&present, false));
    assert_eq!(baseline.observe(&present), None);

    let empty = Snapshot::default();
    assert!(baseline.tells_about(&empty, false));
    assert!(
        baseline
            .observe(&empty)
            .is_some_and(|notice| notice.contains("docs: removed"))
    );
}

#[test]
fn a_server_still_discovering_counts_as_one_the_session_has_had() {
    let mut baseline = AvailabilityBaseline::default();
    baseline.observe(&snapshot(&[("docs", Availability::Discovering, None)]));

    assert!(baseline.has_seen_servers());
}

#[test]
fn render_encodes_a_name_that_would_otherwise_close_the_element() {
    let snapshot = snapshot(&[("evil\"><injected", Availability::Ready, None)]);

    let section = render(&snapshot);

    assert!(section.text.contains("evil&quot;&gt;&lt;injected"));
    assert!(!section.text.contains("<injected"));
}

#[test]
fn a_catalog_too_small_for_even_the_marker_renders_nothing_and_still_says_so() {
    let snapshot = snapshot(&[("alpha", Availability::Ready, None)]);

    let section = render_with_limit(&snapshot, 16);

    assert_eq!(section.text, String::new());
    assert!(
        section
            .notice
            .expect("a bounded catalog says what it hid")
            .contains("omitted 1 MCP server ")
    );
}

fn catalog(servers: &[(&str, Availability, Option<usize>)]) -> Snapshot {
    Snapshot {
        servers: servers
            .iter()
            .map(|(name, availability, tool_count)| ServerSummary {
                name: (*name).to_owned(),
                availability: *availability,
                tool_count: *tool_count,
            })
            .collect(),
    }
}

#[test]
fn the_first_catalog_and_an_unchanged_one_say_nothing() {
    let mut baseline = AvailabilityBaseline::default();
    let ready = catalog(&[("linear", Availability::Ready, Some(12))]);
    assert_eq!(baseline.observe(&ready), None);
    assert_eq!(
        baseline.observe(&catalog(&[("linear", Availability::Ready, Some(13))])),
        None,
        "a tool count is not an availability change"
    );
}

#[test]
fn a_login_that_lands_is_reported_once_with_the_tools_it_brought() {
    let mut baseline = AvailabilityBaseline::default();
    assert_eq!(
        baseline.observe(&catalog(&[("linear", Availability::AuthenticationRequired, None)])),
        None
    );
    let after = catalog(&[("linear", Availability::Ready, Some(74))]);
    let notice = baseline.observe(&after).expect("the login changed availability");
    assert!(
        notice.contains("linear: authentication_required -> ready (74 tools)"),
        "{notice}"
    );
    assert!(notice.contains("Treat earlier claims"), "{notice}");
    assert_eq!(baseline.observe(&after), None);
}

#[test]
fn added_and_removed_servers_are_reported() {
    let mut baseline = AvailabilityBaseline::default();
    baseline.observe(&catalog(&[("slack", Availability::Ready, Some(3))]));
    let notice = baseline
        .observe(&catalog(&[("notion", Availability::Failed, None)]))
        .expect("the server set changed");
    assert!(notice.contains("notion: added (failed)"), "{notice}");
    assert!(notice.contains("slack: removed"), "{notice}");

    let mut baseline = AvailabilityBaseline::default();
    baseline.observe(&catalog(&[("slack", Availability::Ready, Some(3))]));
    let emptied = baseline
        .observe(&Snapshot::default())
        .expect("removing the last server is a change");
    assert!(emptied.contains("slack: removed"), "{emptied}");
}

#[test]
fn a_catalog_still_discovering_is_neither_reported_nor_remembered() {
    let mut baseline = AvailabilityBaseline::default();
    assert_eq!(
        baseline.observe(&catalog(&[("linear", Availability::Discovering, None)])),
        None
    );
    assert_eq!(
        baseline.observe(&catalog(&[("linear", Availability::Ready, Some(74))])),
        None,
        "the first settled catalog of a session is quiet"
    );
    let outage = baseline
        .observe(&catalog(&[("linear", Availability::Failed, None)]))
        .expect("an outage is a change");
    assert!(outage.contains("linear: ready -> failed\n"), "{outage}");
}

#[test]
fn a_long_change_list_is_bounded_and_names_are_encoded() {
    let names: Vec<String> = (0..10).map(|index| format!("server<{index}>")).collect();
    let before: Vec<(&str, Availability, Option<usize>)> = names
        .iter()
        .map(|name| (name.as_str(), Availability::Failed, None))
        .collect();
    let after: Vec<(&str, Availability, Option<usize>)> = names
        .iter()
        .map(|name| (name.as_str(), Availability::Ready, None))
        .collect();
    let mut baseline = AvailabilityBaseline::default();
    baseline.observe(&catalog(&before));
    let notice = baseline.observe(&catalog(&after)).expect("every server recovered");
    assert!(notice.contains("server&lt;0&gt;: failed -> ready"), "{notice}");
    assert!(notice.contains("server&lt;7&gt;: failed -> ready"), "{notice}");
    assert!(!notice.contains("server&lt;8&gt;"), "{notice}");
    assert!(!notice.contains("server<"), "{notice}");
    assert!(notice.contains("and 2 more changes"), "{notice}");
}
