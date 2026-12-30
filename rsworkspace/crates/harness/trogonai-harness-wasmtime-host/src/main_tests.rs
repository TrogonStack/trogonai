//! Unit tests for the runner binary.

use trogonai_harness_wasmtime_host::headless::OutputFormat;

use super::*;

#[test]
fn only_an_isolated_terminal_with_a_provider_gets_a_session_store() {
    use trogonai_harness_wasmtime_host::{Capability, ComponentProfile, declared_capabilities};

    let provider = Some(std::path::Path::new("provider.wasm"));
    for (world, component, session) in [
        ("terminal", provider, true),
        ("terminal", None, false),
        ("core", provider, false),
        ("core", None, false),
    ] {
        let catalog = isolated_state(world, component).capability_catalog();
        for &capability in declared_capabilities(ComponentProfile::Core) {
            let expected = session && capability == Capability::SessionStore;
            assert_eq!(
                catalog.granted(capability),
                expected,
                "{world} {component:?} {capability:?}"
            );
            assert_eq!(
                catalog.available(capability),
                expected,
                "{world} {component:?} {capability:?}"
            );
        }
    }
}

fn owned(raw: &[&str]) -> Vec<String> {
    raw.iter().map(|&value| value.to_owned()).collect()
}

#[test]
fn a_headless_run_reads_its_rules_prompt_and_native_bootstrap() {
    let PreparedHeadless {
        run, native, provider, ..
    } = prepare_headless(owned(&[
        "--native",
        "--allow-workspace-files",
        "--allow",
        "edit",
        "--configuration",
        r#"{"defaultModel":"rust/test1"}"#,
        "--json",
        "--",
        "fix",
        "it",
    ]))
    .expect("valid run");
    assert_eq!(run.prompt, "fix it");
    assert_eq!(run.model, "rust/test1");
    assert_eq!(run.output, OutputFormat::Json);
    assert!(native.expect("native bootstrap").workspace_files);
    assert!(provider.is_none());
    let document: serde_json::Value = serde_json::from_slice(&run.configuration.expect("configuration")).expect("json");
    assert_eq!(document["permissionRules"][0]["permission"], "edit");
}

#[test]
fn a_headless_run_refuses_native_only_components_without_native_and_a_session_to_reopen() {
    for raw in [
        &["--script-sandbox", "s.wasm", "--", "hi"][..],
        &["--lsp-component", "lsp.wasm", "--", "hi"][..],
        &["--session", "s-1", "--", "hi"],
        &["--native", "--session", "s-1", "--", "hi"],
        &["--", "   "],
        &["--allow-workspace-files", "--", "hi"],
    ] {
        assert!(prepare_headless(owned(raw)).is_err(), "{raw:?}");
    }
}

#[test]
fn a_headless_run_carries_code_and_language_components_with_native_mode() {
    let PreparedHeadless {
        native,
        script_sandbox,
        lsp_component,
        ..
    } = prepare_headless(owned(&[
        "--native",
        "--script-sandbox",
        "sandbox.wasm",
        "--lsp-component",
        "language.wasm",
        "--",
        "hi",
    ]))
    .expect("native code and language components");
    assert!(native.is_some());
    assert_eq!(script_sandbox.as_deref(), Some(std::path::Path::new("sandbox.wasm")));
    assert_eq!(lsp_component.as_deref(), Some(std::path::Path::new("language.wasm")));
}

#[test]
fn a_provider_component_is_granted_the_runs_default_model() {
    let prepared = prepare_headless(owned(&[
        "--provider-component",
        "provider.wasm",
        "--configuration",
        r#"{"defaultModel":"rust/test1"}"#,
        "--",
        "hi",
    ]))
    .expect("a provider component needs no --native");
    assert!(prepared.native.is_none());
    let (path, model) = prepared.provider.expect("provider component");
    assert_eq!(path, std::path::Path::new("provider.wasm"));
    assert_eq!(model.as_str(), "rust/test1");
}

#[test]
fn a_provider_component_without_a_default_model_is_a_usage_error() {
    for raw in [
        &["--provider-component", "provider.wasm", "--", "hi"][..],
        &[
            "--provider-component",
            "provider.wasm",
            "--configuration",
            "{}",
            "--",
            "hi",
        ],
    ] {
        let Err(error) = prepare_headless(owned(raw)) else {
            panic!("{raw:?} has no model to grant");
        };
        assert!(error.0.contains("defaultModel"), "{}", error.0);
    }
}

#[test]
fn usage_reports_need_their_own_explicit_native_opt_in() {
    let (_, default) = parse_native_options(["--native".to_owned(), "--allow-network".to_owned()]).unwrap();
    assert!(!default.bootstrap.usage_reports);
    assert!(parse_native_options(["--allow-usage-reports".to_owned()]).is_err());
    let (_, allowed) = parse_native_options(["--native".to_owned(), "--allow-usage-reports".to_owned()]).unwrap();
    assert!(allowed.bootstrap.usage_reports);
    assert!(allowed.bootstrap.network.is_none());
}

#[test]
fn native_flags_are_explicit_and_independent() {
    let (native, RunnerOptions { bootstrap: options, .. }) = parse_native_options([
        "--native".to_owned(),
        "--allow-clipboard".to_owned(),
        "--allow-open-url".to_owned(),
    ])
    .expect("valid native options");
    assert!(native);
    assert!(options.clipboard);
    assert!(!options.workspace_execute);
    assert!(!options.workspace_files);
    assert!(options.open_url);
}

#[test]
fn file_tools_and_execution_are_granted_apart() {
    let (_, options) =
        parse_native_options(["--native".to_owned(), "--allow-workspace-files".to_owned()]).expect("file grant");
    assert!(options.bootstrap.workspace_files);
    assert!(!options.bootstrap.workspace_execute);

    let (_, options) =
        parse_native_options(["--native".to_owned(), "--allow-workspace-execute".to_owned()]).expect("execute grant");
    assert!(!options.bootstrap.workspace_files);
    assert!(options.bootstrap.workspace_execute);

    assert!(parse_native_options(["--allow-workspace-files".to_owned()]).is_err());
}

#[test]
fn tool_components_accumulate_in_order_and_need_native_mode() {
    let (_, options) = parse_native_options([
        "--native".to_owned(),
        "--tool-component".to_owned(),
        "a.wasm".to_owned(),
        "--tool-component".to_owned(),
        "b.wasm".to_owned(),
    ])
    .expect("two components");
    let paths: Vec<_> = options
        .bootstrap
        .tool_components
        .iter()
        .map(|path| path.as_path().to_path_buf())
        .collect();
    assert_eq!(
        paths,
        [std::path::PathBuf::from("a.wasm"), std::path::PathBuf::from("b.wasm")]
    );
    assert!(!options.bootstrap.workspace_files);

    assert!(parse_native_options(["--tool-component".to_owned(), "a.wasm".to_owned()]).is_err());
}

#[test]
fn a_provider_component_is_named_once_and_does_not_need_native_mode() {
    // Unlike the sandbox and language-server components it grants the guest
    // nothing of the machine, so the default-deny host accepts it too.
    let (native, options) = parse_native_options(["--provider-component".to_owned(), "provider.wasm".to_owned()])
        .expect("a provider component");
    assert!(!native);
    assert_eq!(
        options.provider_component,
        Some(std::path::PathBuf::from("provider.wasm"))
    );

    assert!(parse_native_options(["--provider-component".to_owned()]).is_err());
    assert!(
        parse_native_options([
            "--provider-component".to_owned(),
            "a.wasm".to_owned(),
            "--provider-component".to_owned(),
            "b.wasm".to_owned(),
        ])
        .is_err()
    );
}

#[test]
fn terminal_provider_grants_follow_the_launch_document_model() {
    let launch = br#"{"model":" reference/offline "}"#;
    let model = provider_component_model("terminal", Some(launch)).expect("a terminal model");
    assert_eq!(model.as_str(), "reference/offline");
    assert!(provider_component_model("terminal", Some(br#"{"defaultModel":"reference/offline"}"#)).is_err());
    assert!(provider_component_model("terminal", None).is_err());
    assert!(provider_component_model("headless", Some(launch)).is_err());
}

#[test]
fn a_provider_component_is_granted_the_configured_default_model() {
    let model =
        provider_component_model("core", Some(br#"{"defaultModel":"reference/offline"}"#)).expect("a default model");
    assert_eq!(model.as_str(), "reference/offline");

    assert!(provider_component_model("core", None).is_err());
    assert!(provider_component_model("core", Some(b"not json")).is_err());
    assert!(provider_component_model("core", Some(br#"{"model":"reference/offline"}"#)).is_err());
    assert!(provider_component_model("core", Some(br#"{"defaultModel":7}"#)).is_err());
}

#[test]
fn a_script_sandbox_is_named_once_and_needs_native_mode() {
    let (_, options) = parse_native_options([
        "--native".to_owned(),
        "--script-sandbox".to_owned(),
        "sandbox.wasm".to_owned(),
    ])
    .expect("a sandbox");
    assert_eq!(options.script_sandbox, Some(std::path::PathBuf::from("sandbox.wasm")));

    assert!(parse_native_options(["--script-sandbox".to_owned(), "sandbox.wasm".to_owned()]).is_err());
    assert!(parse_native_options(["--native".to_owned(), "--script-sandbox".to_owned()]).is_err());
    assert!(
        parse_native_options([
            "--native".to_owned(),
            "--script-sandbox".to_owned(),
            "a.wasm".to_owned(),
            "--script-sandbox".to_owned(),
            "b.wasm".to_owned(),
        ])
        .is_err()
    );
}

#[test]
fn the_lsp_component_is_named_once_and_needs_native_mode() {
    let (_, options) = parse_native_options([
        "--native".to_owned(),
        "--lsp-component".to_owned(),
        "trogonai-lsp.wasm".to_owned(),
    ])
    .expect("a language-server component");
    assert_eq!(
        options.lsp_component,
        Some(std::path::PathBuf::from("trogonai-lsp.wasm"))
    );

    assert!(
        parse_native_options(["--lsp-component".to_owned(), "trogonai-lsp.wasm".to_owned()]).is_err(),
        "language servers start processes, so they need native mode"
    );
    assert!(parse_native_options(["--native".to_owned(), "--lsp-component".to_owned()]).is_err());
    assert!(
        parse_native_options([
            "--native".to_owned(),
            "--lsp-component".to_owned(),
            "a.wasm".to_owned(),
            "--lsp-component".to_owned(),
            "b.wasm".to_owned(),
        ])
        .is_err()
    );
}

#[test]
fn a_tool_component_needs_a_non_empty_path() {
    assert!(parse_native_options(["--native".to_owned(), "--tool-component".to_owned()]).is_err());
    assert!(parse_native_options(["--native".to_owned(), "--tool-component".to_owned(), String::new(),]).is_err());
}

#[test]
fn workspace_admission_for_tools_is_not_the_native_file_tools_grant() {
    let (_, options) =
        parse_native_options(["--native".to_owned(), "--admit-workspace".to_owned()]).expect("admission");
    assert!(options.bootstrap.admit_workspace);
    assert!(!options.bootstrap.workspace_files);
    assert!(parse_native_options(["--admit-workspace".to_owned()]).is_err());
}

#[test]
fn process_admission_for_tools_is_not_the_native_execute_grant() {
    let (_, options) = parse_native_options([
        "--native".to_owned(),
        "--admit-workspace".to_owned(),
        "--admit-process".to_owned(),
    ])
    .expect("admission");
    assert!(options.bootstrap.admit_process);
    assert!(!options.bootstrap.workspace_execute);
    assert!(parse_native_options(["--admit-process".to_owned()]).is_err());
}

#[test]
fn terminal_admission_for_tools_is_its_own_flag() {
    let (_, options) = parse_native_options([
        "--native".to_owned(),
        "--admit-workspace".to_owned(),
        "--admit-pty".to_owned(),
    ])
    .expect("admission");
    assert!(options.bootstrap.admit_pty);
    assert!(!options.bootstrap.admit_process);
    assert!(parse_native_options(["--admit-pty".to_owned()]).is_err());
}

#[test]
fn desktop_admission_for_tools_is_its_own_flag() {
    let (_, options) = parse_native_options([
        "--native".to_owned(),
        "--admit-workspace".to_owned(),
        "--admit-desktop".to_owned(),
    ])
    .expect("admission");
    assert!(options.bootstrap.admit_desktop);
    assert!(!options.bootstrap.open_url);
    assert!(!options.bootstrap.admit_process);
    assert!(!options.bootstrap.admit_pty);
    assert!(parse_native_options(["--admit-desktop".to_owned()]).is_err());
    let (_, others) = parse_native_options([
        "--native".to_owned(),
        "--admit-workspace".to_owned(),
        "--admit-process".to_owned(),
        "--admit-pty".to_owned(),
        "--allow-open-url".to_owned(),
    ])
    .expect("other admissions");
    assert!(!others.bootstrap.admit_desktop);
}

#[test]
fn network_admission_for_tools_is_not_the_network_grant() {
    let (_, options) = parse_native_options([
        "--native".to_owned(),
        "--allow-network-to".to_owned(),
        "docs.example".to_owned(),
        "--admit-network".to_owned(),
    ])
    .expect("admission");
    assert!(options.bootstrap.admit_network);
    assert_eq!(
        options.bootstrap.network,
        Some(NetworkGrant::to_hosts(["docs.example"]))
    );

    let (_, options) =
        parse_native_options(["--native".to_owned(), "--allow-network".to_owned()]).expect("grant alone");
    assert!(!options.bootstrap.admit_network);
    assert!(parse_native_options(["--admit-network".to_owned()]).is_err());
}

#[test]
fn a_configuration_document_is_passed_through_untouched_without_native_mode() {
    let (native, options) = parse_native_options(["--configuration".to_owned(), r#"{"resume":"last"}"#.to_owned()])
        .expect("configuration does not need --native");
    assert!(!native);
    assert_eq!(options.configuration.as_deref(), Some(&br#"{"resume":"last"}"#[..]));
    assert!(!options.bootstrap.clipboard);
}

#[test]
fn a_configuration_document_needs_a_value_and_is_given_once() {
    assert!(parse_native_options(["--configuration".to_owned()]).is_err());
    assert!(
        parse_native_options([
            "--configuration".to_owned(),
            "{}".to_owned(),
            "--configuration".to_owned(),
            "{}".to_owned(),
        ])
        .is_err()
    );
}

#[test]
fn dangerous_flags_without_native_mode_are_rejected() {
    assert!(parse_native_options(["--allow-workspace-execute".to_owned()]).is_err());
    assert!(parse_native_options(["--allow-network".to_owned()]).is_err());
    assert!(parse_native_options(["--allow-network-to".to_owned(), "api.example".to_owned()]).is_err());
}

#[test]
fn the_network_stays_denied_unless_granted() {
    let (_, options) = parse_native_options(["--native".to_owned()]).expect("native mode");
    assert_eq!(options.bootstrap.network, None);

    let (_, options) =
        parse_native_options(["--native".to_owned(), "--allow-network".to_owned()]).expect("network grant");
    assert_eq!(options.bootstrap.network, Some(NetworkGrant::any_host()));
}

#[test]
fn network_hosts_accumulate_and_exclude_the_open_grant() {
    let (_, options) = parse_native_options([
        "--native".to_owned(),
        "--allow-network-to".to_owned(),
        "api.example".to_owned(),
        "--allow-network-to".to_owned(),
        "models.example".to_owned(),
    ])
    .expect("two hosts");
    assert_eq!(
        options.bootstrap.network,
        Some(NetworkGrant::to_hosts(["api.example", "models.example"]))
    );

    assert!(parse_native_options(["--native".to_owned(), "--allow-network-to".to_owned()]).is_err());
    assert!(
        parse_native_options([
            "--native".to_owned(),
            "--allow-network".to_owned(),
            "--allow-network-to".to_owned(),
            "api.example".to_owned(),
        ])
        .is_err()
    );
    assert!(
        parse_native_options([
            "--native".to_owned(),
            "--allow-network-to".to_owned(),
            "api.example".to_owned(),
            "--allow-network".to_owned(),
        ])
        .is_err()
    );
}

#[test]
fn the_session_store_is_selected_without_changing_other_options() {
    let (native, RunnerOptions { bootstrap: options, .. }) =
        parse_native_options(["--native".to_owned(), "--session-store".to_owned(), "memory".to_owned()])
            .expect("independent session selection");

    assert!(native);
    assert_eq!(options.session_store, StoreSelection::Memory);
    assert_eq!(options.oauth_store, StoreSelection::Native);
    assert_eq!(options.config_store, StoreSelection::Native);
    assert_eq!(options.prompt_history, StoreSelection::Native);
    assert_eq!(options.result_store, StoreSelection::Native);
    assert!(!options.clipboard);
}

#[test]
fn native_mode_selects_the_native_backend_for_every_store_slot() {
    let (native, RunnerOptions { bootstrap: options, .. }) =
        parse_native_options(["--native".to_owned()]).expect("native mode");

    assert!(native);
    assert_eq!(options.session_store, StoreSelection::Native);
    assert_eq!(options.oauth_store, StoreSelection::Native);
    assert_eq!(options.config_store, StoreSelection::Native);
    assert_eq!(options.prompt_history, StoreSelection::Native);
    assert_eq!(options.result_store, StoreSelection::Native);
    assert!(!overrides_native_stores(&options));
}

#[test]
fn every_store_slot_accepts_native_memory_and_none() {
    let slots = [
        "--session-store",
        "--oauth-store",
        "--config-store",
        "--prompt-history",
        "--result-store",
    ];
    for slot in slots {
        for (value, expected) in [
            ("native", StoreSelection::Native),
            ("memory", StoreSelection::Memory),
            ("none", StoreSelection::None),
        ] {
            let (_, RunnerOptions { bootstrap: options, .. }) =
                parse_native_options(["--native".to_owned(), slot.to_owned(), value.to_owned()])
                    .unwrap_or_else(|error| panic!("{slot} {value}: {error}"));
            let chosen = match slot {
                "--session-store" => options.session_store,
                "--oauth-store" => options.oauth_store,
                "--config-store" => options.config_store,
                "--prompt-history" => options.prompt_history,
                _ => options.result_store,
            };
            assert_eq!(chosen, expected, "{slot} {value}");
        }
    }
}

#[test]
fn a_store_slot_refuses_a_backend_that_is_not_one_of_the_three() {
    assert!(parse_native_options(["--native".to_owned(), "--session-store".to_owned(), "sqlite".to_owned(),]).is_err());
    assert!(parse_native_options(["--native".to_owned(), "--oauth-store".to_owned()]).is_err());
}

#[test]
fn session_store_selection_requires_native_mode() {
    assert!(parse_native_options(["--session-store".to_owned(), "none".to_owned()]).is_err());
}

#[test]
fn each_store_slot_is_selected_independently() {
    let (native, RunnerOptions { bootstrap: options, .. }) = parse_native_options([
        "--native".to_owned(),
        "--session-store".to_owned(),
        "memory".to_owned(),
        "--oauth-store".to_owned(),
        "native".to_owned(),
        "--config-store".to_owned(),
        "memory".to_owned(),
        "--prompt-history".to_owned(),
        "none".to_owned(),
        "--result-store".to_owned(),
        "none".to_owned(),
    ])
    .expect("independent store flags");

    assert!(native);
    assert_eq!(options.session_store, StoreSelection::Memory);
    assert_eq!(options.oauth_store, StoreSelection::Native);
    assert_eq!(options.config_store, StoreSelection::Memory);
    assert_eq!(options.prompt_history, StoreSelection::None);
    assert_eq!(options.result_store, StoreSelection::None);
}

#[test]
fn a_stdio_mcp_grant_needs_native_mode_and_one_absolute_path() {
    for raw in [
        &["--mcp-stdio-config", "/grant.json"][..],
        &["--native", "--mcp-stdio-config"],
        &["--native", "--mcp-stdio-config", "relative.json"],
        &[
            "--native",
            "--mcp-stdio-config",
            "/first",
            "--mcp-stdio-config",
            "/second",
        ],
    ] {
        assert!(parse_native_options(owned(raw)).is_err(), "{raw:?}");
    }
    let prepared = prepare_headless(owned(&["--native", "--mcp-stdio-config", "/grant.json", "--", "hello"])).unwrap();
    assert_eq!(
        prepared.mcp_stdio_config.as_deref(),
        Some(std::path::Path::new("/grant.json"))
    );
}

#[test]
fn terminal_journal_requires_a_native_host_and_one_explicit_session() {
    assert!(parse_native_options(owned(&["--terminal-journal"])).is_err());
    assert!(parse_native_options(owned(&["--native", "--terminal-journal", "--terminal-journal"])).is_err());
    let (_, options) = parse_native_options(owned(&["--native", "--terminal-journal"])).expect("native grant");
    assert!(options.terminal_journal);
    assert!(terminal_journal_root(None).is_err());
    assert!(terminal_journal_root(Some(br#"{"resume":"last"}"#)).is_err());
    assert_eq!(
        terminal_journal_root(Some(br#"{"resume":{"id":"root"}} "#))
            .unwrap()
            .as_str(),
        "root"
    );
}
