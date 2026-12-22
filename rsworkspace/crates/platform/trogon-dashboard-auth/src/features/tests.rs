use super::*;

#[test]
fn only_explicit_features_are_available_and_each_server_publishes_its_own() {
    let empty = DashboardFeatures::default();
    assert_eq!(
        serde_json::to_string(&empty).unwrap(),
        r#"{"kind":"DashboardFeatures","spec":{"enabled":[]}}"#
    );
    assert!(!empty.enabled(DashboardFeature::Board));
    let off = DashboardFeatures::from_toml("kind = 'DashboardFeatures'\n[spec]\nenabled = []").unwrap();
    assert_eq!(off, empty);
    let console =
        DashboardFeatures::from_toml("kind = 'DashboardFeatures'\n[spec]\nenabled = ['provider-settings', 'setup']")
            .unwrap();
    assert_eq!(console.board_capabilities(), empty);
    let all = DashboardFeatures::from_toml(
            r#"kind = "DashboardFeatures"
            [spec]
            enabled = ["board", "provider-settings", "gateway", "worker-access", "request-history", "setup", "sample-dashboard"]"#,
        ).unwrap();
    assert_eq!(
        serde_json::to_string(&all.board_capabilities()).unwrap(),
        r#"{"kind":"DashboardFeatures","spec":{"enabled":["board"]}}"#
    );
}

#[test]
fn invalid_input_never_enables_a_subset() {
    for input in [
        "",
        r#"{"kind":"DashboardFeatures","spec":{"enabled":["board"]}}"#,
        "kind = 'DashboardFeatures'",
        "[spec]\nenabled = ['board']",
        "kind = 'Other'\n[spec]\nenabled = ['board']",
        "kind = 'DashboardFeatures'\nspec = [['board']]",
        "kind = 'DashboardFeatures'\n[spec]\nenabled = [{board = {}}]",
        "kind = 'DashboardFeatures'\n[spec]\nenabled = 'board'",
        "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board', true]",
        "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board', 'unknown']",
        "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board', 'board']",
        "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board', 'gateway']",
        "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board']\nenabled = []",
        "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board']\nextra = true",
        "kind = 'DashboardFeatures'\nextra = true\n[spec]\nenabled = []",
    ] {
        assert!(DashboardFeatures::from_toml(input).is_err(), "{input}");
    }
}
