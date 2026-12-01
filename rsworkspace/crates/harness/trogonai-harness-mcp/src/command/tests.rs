use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::auth::IssuerMismatchSource;
use crate::command_provider::{LogoutResult, ServerAuthentication, ServerCatalog, ServerFeatures};
use crate::config_store::load_config_from_path;
use crate::contract::McpTransport;

const HOME: &str = "/home/dev";

#[derive(Default)]
struct Catalog {
    summary: Option<String>,
    listing: String,
    summary_calls: AtomicUsize,
    listing_calls: AtomicUsize,
}

impl ServerCatalog for Catalog {
    fn list_servers_and_tools(&self) -> Result<String, ProviderError> {
        self.listing_calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.listing.clone())
    }

    fn summarize_servers(&self) -> Result<Option<String>, ProviderError> {
        self.summary_calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.summary.clone())
    }
}

fn commands() -> (McpCommands, MemoryFileSystem) {
    let files = MemoryFileSystem::new();
    (McpCommands::new(Arc::new(files.clone())), files)
}

fn answer(rest: &str, request: &Request<'_>) -> Outcome {
    let (commands, _files) = commands();
    block_on(commands.handle(rest, request)).expect("the fixture answers")
}

fn block(outcome: &Outcome) -> &str {
    match &outcome.display {
        Display::Block(text) => text,
        Display::Line(text) => panic!("expected a block, got the line {text:?}"),
    }
}

fn shown_line(outcome: &Outcome) -> &str {
    match &outcome.display {
        Display::Line(text) => text,
        Display::Block(text) => panic!("expected a line, got the block {text:?}"),
    }
}

use futures_executor::block_on;

#[test]
fn an_empty_line_prefers_the_summary_and_list_asks_for_the_whole_thing() {
    let catalog = Catalog {
        summary: Some("MCP: no servers configured.".to_owned()),
        listing: "No MCP servers configured.\n".to_owned(),
        ..Catalog::default()
    };
    let request = Request::new(&catalog);

    let summarized = answer("", &request);
    assert_eq!(block(&summarized), "MCP: no servers configured.");
    assert!(!summarized.reload);
    assert_eq!(catalog.summary_calls.load(Ordering::Relaxed), 1);
    assert_eq!(catalog.listing_calls.load(Ordering::Relaxed), 0);

    let listed = answer("list", &request);
    assert_eq!(block(&listed), "No MCP servers configured.\n");
    assert_eq!(catalog.listing_calls.load(Ordering::Relaxed), 1);
}

#[test]
fn a_session_offering_no_summary_falls_back_to_the_whole_listing() {
    let catalog = Catalog {
        summary: None,
        listing: "servers\n".to_owned(),
        ..Catalog::default()
    };
    let request = Request::new(&catalog);

    assert_eq!(block(&answer("", &request)), "servers\n");
    assert_eq!(catalog.listing_calls.load(Ordering::Relaxed), 1);
}

#[test]
fn the_path_is_the_profiles_own_and_reload_says_it_is_reloading() {
    let catalog = Catalog::default();
    let request = Request {
        home: Some(HOME),
        ..Request::new(&catalog)
    };

    let path = answer("path", &request);
    assert_eq!(
        shown_line(&path),
        Profile::in_home(HOME).mcp_config().display().to_string()
    );
    assert!(!path.reload);

    let reload = answer("reload", &request);
    assert_eq!(shown_line(&reload), "Evaluating trusted profile MCP configuration.");
    assert!(reload.reload);
    assert!(reload.report_reload);
}

#[test]
fn a_command_needing_the_profile_says_so_when_there_is_no_home() {
    let catalog = Catalog::default();
    let request = Request::new(&catalog);

    assert_eq!(shown_line(&answer("path", &request)), "HOME is not available.");
}

#[test]
fn adding_writes_the_profile_and_removing_it_twice_reports_it_gone() {
    let catalog = Catalog::default();
    let request = Request {
        home: Some(HOME),
        ..Request::new(&catalog)
    };
    let files = MemoryFileSystem::new();
    let commands = McpCommands::new(Arc::new(files.clone()));
    let config_path = Profile::in_home(HOME).mcp_config();

    let added = block_on(commands.handle("add fs node server.js", &request)).expect("added");
    assert_eq!(shown_line(&added), "Saved MCP server 'fs'.");
    assert!(added.reload);

    let configs = block_on(load_config_from_path(&files, &config_path)).expect("the profile");
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].name, "fs");
    assert!(matches!(configs[0].transport, McpTransport::Stdio));
    assert_eq!(configs[0].command.as_deref(), Some("node"));
    assert_eq!(configs[0].args, vec!["server.js".to_owned()]);

    let removed = block_on(commands.handle("remove fs", &request)).expect("removed");
    assert_eq!(shown_line(&removed), "Removed MCP server 'fs'.");
    assert!(removed.reload);

    let missing = block_on(commands.handle("remove fs", &request)).expect("still answers");
    assert_eq!(shown_line(&missing), "MCP server 'fs' not found.");
    assert!(!missing.reload);
}

#[test]
fn adding_the_slack_preset_guides_the_user_to_its_existing_auth_action() {
    let catalog = Catalog::default();
    let request = Request {
        home: Some(HOME),
        ..Request::new(&catalog)
    };
    let files = MemoryFileSystem::new();
    let commands = McpCommands::new(Arc::new(files.clone()));

    let added = block_on(commands.handle(
        "add --preset slack --client-id app-id --client-secret-env SLACK_APP_SECRET",
        &request,
    ))
    .expect("preset added");

    assert_eq!(
        shown_line(&added),
        "Saved MCP server 'slack'. Run `/mcp auth slack --open` to authenticate the Slack app."
    );
    assert!(added.reload);
}

#[test]
fn a_name_the_profile_will_not_take_reports_the_save_rather_than_the_reason() {
    let catalog = Catalog::default();
    let request = Request {
        home: Some(HOME),
        ..Request::new(&catalog)
    };

    assert_eq!(
        shown_line(&answer("add bad/name node", &request)),
        "Failed to save MCP server config."
    );
}

#[test]
fn every_usage_line_is_the_one_for_the_subcommand_that_was_short() {
    let catalog = Catalog::default();
    let request = Request {
        home: Some(HOME),
        ..Request::new(&catalog)
    };

    for (line, expected) in [
        ("add server", crate::command_provider::ADD_USAGE),
        ("logout a b", "usage: /mcp logout <name>"),
        (
            "auth",
            "usage: /mcp [list|resource|prompt|add|remove|path|reload|auth|logout]",
        ),
        ("auth name extra", "usage: /mcp auth <name> [--open]"),
        ("auth name --nope", "usage: /mcp auth <name> [--open]"),
        (
            "wat",
            "usage: /mcp [list|resource|prompt|add|remove|path|reload|auth|logout]",
        ),
    ] {
        assert_eq!(shown_line(&answer(line, &request)), expected, "for {line:?}");
    }
}

#[derive(Default)]
struct Features {
    calls: AtomicUsize,
}

impl ServerFeatures for Features {
    fn read_resource(&self, server_name: &str, uri: &str) -> Result<String, ProviderError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(server_name, "server-a");
        assert_eq!(uri, "git+ssh://host/repo?ref=main#README");
        Ok("resource\n".to_owned())
    }

    fn get_prompt(&self, server_name: &str, prompt_name: &str, arguments_json: &str) -> Result<String, ProviderError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(server_name, "server-b");
        assert_eq!(prompt_name, "shared");
        assert_eq!(arguments_json, "{\"tone\":\"very brief\"}");
        Ok("prompt\n".to_owned())
    }

    fn complete_prompt(
        &self,
        server_name: &str,
        prompt_name: &str,
        argument_name: &str,
        value: &str,
    ) -> Result<String, ProviderError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(server_name, "server-b");
        assert_eq!(prompt_name, "shared");
        assert_eq!(argument_name, "tone");
        assert_eq!(value, "very brief");
        Ok("completion\n".to_owned())
    }
}

#[test]
fn a_feature_command_hands_over_exactly_what_was_typed_after_the_fixed_words() {
    let catalog = Catalog::default();
    let features = Features::default();
    let request = Request {
        features: Some(&features),
        ..Request::new(&catalog)
    };

    assert_eq!(
        block(&answer(
            "resource read server-a git+ssh://host/repo?ref=main#README",
            &request
        )),
        "resource\n"
    );
    assert_eq!(
        block(&answer(
            "prompt get server-b shared {\"tone\":\"very brief\"}",
            &request
        )),
        "prompt\n"
    );
    assert_eq!(
        block(&answer("prompt complete server-b shared tone very brief", &request)),
        "completion\n"
    );
    assert_eq!(
        shown_line(&answer("prompt get shared", &request)),
        "usage: /mcp prompt get <server> <name> [arguments-json]"
    );
    assert_eq!(features.calls.load(Ordering::Relaxed), 3);
}

#[test]
fn a_prompt_asked_for_without_arguments_is_asked_for_with_an_empty_object() {
    struct Arguments;
    impl ServerFeatures for Arguments {
        fn get_prompt(
            &self,
            _server_name: &str,
            _prompt_name: &str,
            arguments_json: &str,
        ) -> Result<String, ProviderError> {
            assert_eq!(arguments_json, "{}");
            Ok("prompt\n".to_owned())
        }
    }

    let catalog = Catalog::default();
    let arguments = Arguments;
    let request = Request {
        features: Some(&arguments),
        ..Request::new(&catalog)
    };

    assert_eq!(block(&answer("prompt get a b", &request)), "prompt\n");
}

#[test]
fn a_capability_nobody_wired_up_reads_the_same_as_one_that_declined_it() {
    struct Declines;
    impl ServerFeatures for Declines {}

    let catalog = Catalog::default();
    let declines = Declines;
    let unwired = Request::new(&catalog);
    let wired = Request {
        features: Some(&declines),
        ..Request::new(&catalog)
    };

    for line in [
        "resource list a",
        "resource read a uri",
        "resource complete a t v value",
        "prompt list a",
        "prompt get a b",
        "prompt complete a b c d",
    ] {
        assert_eq!(
            shown_line(&answer(line, &unwired)),
            shown_line(&answer(line, &wired)),
            "for {line:?}"
        );
    }

    assert_eq!(
        shown_line(&answer("resource list a", &unwired)),
        "MCP resources are unavailable here."
    );
    assert_eq!(
        shown_line(&answer("prompt complete a b c d", &wired)),
        "MCP prompt completion is unavailable here."
    );
}

#[test]
fn a_feature_that_failed_names_the_failure_beside_what_was_being_done() {
    struct Fails;
    impl ServerFeatures for Fails {
        fn list_prompts(&self, _server_name: &str) -> Result<String, ProviderError> {
            Err(ProviderError::failed("McpServerNotFound"))
        }
    }

    let catalog = Catalog::default();
    let fails = Fails;
    let request = Request {
        features: Some(&fails),
        ..Request::new(&catalog)
    };

    assert_eq!(
        shown_line(&answer("prompt list a", &request)),
        "MCP prompt listing failed: McpServerNotFound."
    );
}

#[test]
fn every_feature_subcommand_typed_short_shows_its_own_usage() {
    let catalog = Catalog::default();
    let features = Features::default();
    let request = Request {
        features: Some(&features),
        ..Request::new(&catalog)
    };

    assert_eq!(
        shown_line(&handle_resource_command("", &request)),
        "usage: /mcp resource [list|templates|read|complete] ..."
    );
    assert_eq!(
        shown_line(&handle_prompt_command("", &request)),
        "usage: /mcp prompt [list|get|complete] ..."
    );

    for (line, expected) in [
        (
            "resource wat",
            "usage: /mcp resource [list|templates|read|complete] ...",
        ),
        (
            "resource list",
            "usage: /mcp resource list <server> or /mcp resource templates <server>",
        ),
        (
            "resource templates a b",
            "usage: /mcp resource list <server> or /mcp resource templates <server>",
        ),
        ("resource read a", "usage: /mcp resource read <server> <uri>"),
        (
            "resource complete a b",
            "usage: /mcp resource complete <server> <uri-template> <variable> [value]",
        ),
        ("prompt wat", "usage: /mcp prompt [list|get|complete] ..."),
        ("prompt list", "usage: /mcp prompt list <server>"),
        ("prompt list a b", "usage: /mcp prompt list <server>"),
        (
            "prompt complete a b",
            "usage: /mcp prompt complete <server> <name> <argument> [value]",
        ),
    ] {
        assert_eq!(shown_line(&answer(line, &request)), expected, "for {line:?}");
    }
    assert_eq!(features.calls.load(Ordering::Relaxed), 0);
}

#[derive(Default)]
struct Authentication {
    validations: AtomicUsize,
    authentications: AtomicUsize,
    logouts: AtomicUsize,
    logout_result: LogoutResult,
}

#[async_trait(?Send)]
impl ServerAuthentication for Authentication {
    fn validate_authentication_server(&self, name: &str) -> Result<(), ProviderError> {
        self.validations.fetch_add(1, Ordering::Relaxed);
        if name == "local" {
            return Err(ProviderError::failed("McpAuthenticationNotRemote"));
        }
        Ok(())
    }

    async fn authenticate_server(&self, name: &str) -> Result<AuthenticationStart, ProviderError> {
        self.authentications.fetch_add(1, Ordering::Relaxed);
        if name == "busy" {
            return Ok(AuthenticationStart::Busy);
        }
        Ok(AuthenticationStart::Started)
    }

    fn logout_server(&self, _name: &str) -> Result<LogoutResult, ProviderError> {
        self.logouts.fetch_add(1, Ordering::Relaxed);
        Ok(self.logout_result)
    }
}

#[test]
fn authenticating_asks_before_it_opens_a_browser_and_only_then_authenticates() {
    let catalog = Catalog::default();
    let authentication = Authentication::default();
    let request = Request {
        home: Some(HOME),
        authentication: Some(&authentication),
        ..Request::new(&catalog)
    };

    let asked = answer("auth remote", &request);
    assert_eq!(
        shown_line(&asked),
        "Run /mcp auth remote --open to confirm opening your browser."
    );
    assert!(!asked.reload);
    assert_eq!(authentication.validations.load(Ordering::Relaxed), 1);
    assert_eq!(authentication.authentications.load(Ordering::Relaxed), 0);

    let authenticated = answer("auth remote --open", &request);
    assert_eq!(
        shown_line(&authenticated),
        "Waiting for MCP authentication for 'remote'. You can continue working while the \
             browser flow completes."
    );
    assert!(!authenticated.reload);
    assert_eq!(authentication.validations.load(Ordering::Relaxed), 2);
    assert_eq!(authentication.authentications.load(Ordering::Relaxed), 1);

    let refused = answer("auth local", &request);
    assert_eq!(
        shown_line(&refused),
        "MCP authentication for 'local' failed: McpAuthenticationNotRemote."
    );
    assert_eq!(authentication.authentications.load(Ordering::Relaxed), 1);
}

#[test]
fn a_busy_authentication_says_so_instead_of_starting_a_second_one() {
    let catalog = Catalog::default();
    let authentication = Authentication::default();
    let request = Request {
        home: Some(HOME),
        authentication: Some(&authentication),
        ..Request::new(&catalog)
    };

    let busy = answer("auth busy --open", &request);
    assert_eq!(
        shown_line(&busy),
        "MCP authentication for 'busy' is already in progress or MCP configuration is \
             reloading."
    );
    assert!(!busy.reload);
}

#[test]
fn a_rejected_issuer_quotes_both_of_them_and_says_where_to_write_the_right_one() {
    let mismatch = IssuerMismatch::new(
        IssuerMismatchSource::AuthorizationMetadata,
        "https://signin.auth.plain.com/",
        "https://signin.auth.plain.com",
    );

    assert_eq!(
        issuer_mismatch_message("mismatch", &mismatch),
        "MCP authentication for 'mismatch' was rejected: expected issuer \
             \"https://signin.auth.plain.com/\" but metadata returned \
             \"https://signin.auth.plain.com\". Add \
             \"oauth\":{\"issuer\":\"https://signin.auth.plain.com\"} to this server's entry in \
             ~/.trogonai-agent/mcp.json and retry."
    );
}

#[test]
fn an_issuer_carrying_control_bytes_is_escaped_before_it_is_quoted_back() {
    let mismatch = IssuerMismatch::new(
        IssuerMismatchSource::AuthorizationMetadata,
        "https://good/",
        "https://evil\u{1b}[2J",
    );

    let shown = issuer_mismatch_message("a", &mismatch);
    assert!(!shown.contains('\u{1b}'), "escape reached the line: {shown:?}");
    assert!(shown.contains("https://evil"), "{shown:?}");
}

#[test]
fn logging_out_reports_removal_and_revocation_apart() {
    let catalog = Catalog::default();

    let removed = Authentication {
        logout_result: LogoutResult {
            removed: true,
            revocation_failed: false,
        },
        ..Authentication::default()
    };
    let request = Request {
        home: Some(HOME),
        authentication: Some(&removed),
        ..Request::new(&catalog)
    };
    let outcome = answer("logout remote", &request);
    assert_eq!(shown_line(&outcome), "Logged out of MCP server 'remote'.");
    assert!(outcome.reload);
    assert_eq!(removed.logouts.load(Ordering::Relaxed), 1);

    let stranded = Authentication {
        logout_result: LogoutResult {
            removed: true,
            revocation_failed: true,
        },
        ..Authentication::default()
    };
    let request = Request {
        home: Some(HOME),
        authentication: Some(&stranded),
        ..Request::new(&catalog)
    };
    let outcome = answer("logout remote", &request);
    assert_eq!(
        shown_line(&outcome),
        "Logged out of MCP server 'remote' locally; remote revocation failed."
    );
    assert!(outcome.reload);

    let absent = Authentication::default();
    let request = Request {
        home: Some(HOME),
        authentication: Some(&absent),
        ..Request::new(&catalog)
    };
    let outcome = answer("logout remote", &request);
    assert_eq!(shown_line(&outcome), "No stored MCP credentials found for 'remote'.");
    assert!(!outcome.reload);
}

#[test]
fn a_session_that_cannot_authenticate_says_so_at_the_command_that_asks() {
    let catalog = Catalog::default();
    let request = Request {
        home: Some(HOME),
        ..Request::new(&catalog)
    };

    assert_eq!(
        shown_line(&answer("auth remote", &request)),
        "Interactive MCP authentication is unavailable here."
    );
    assert_eq!(
        shown_line(&answer("logout remote", &request)),
        "MCP logout is unavailable here."
    );
}

#[test]
fn a_profile_nobody_wrote_and_a_home_nobody_named_both_look_clear() {
    let (commands, _files) = commands();

    assert_eq!(block_on(commands.inspect(None)), ProfileConfigDiagnostic::Clear);
    assert_eq!(block_on(commands.inspect(Some(HOME))), ProfileConfigDiagnostic::Clear);
}

#[test]
fn a_profile_that_will_not_load_names_what_stopped_it() {
    let files = MemoryFileSystem::new().with_file(
        Profile::in_home(HOME)
            .mcp_config()
            .to_str()
            .expect("a path built from ASCII"),
        "{ not json",
    );
    let commands = McpCommands::new(Arc::new(files));

    let ProfileConfigDiagnostic::Failed(failure) = block_on(commands.inspect(Some(HOME))) else {
        panic!("a profile that will not load reports its failure");
    };
    assert_eq!(failure.name(), "McpConfigInvalidJson");
}

#[test]
fn a_profile_the_port_wrote_loads_clean_again() {
    let catalog = Catalog::default();
    let request = Request {
        home: Some(HOME),
        ..Request::new(&catalog)
    };
    let files = MemoryFileSystem::new();
    let commands = McpCommands::new(Arc::new(files));

    block_on(commands.handle("add fs node server.js", &request)).expect("added");

    assert_eq!(block_on(commands.inspect(Some(HOME))), ProfileConfigDiagnostic::Clear);
}

#[test]
fn a_token_is_taken_up_to_the_next_blank_and_the_rest_is_left_whole() {
    let mut input = "  first\tsecond   third rest of it";
    assert_eq!(take_token(&mut input), Some("first"));
    assert_eq!(take_token(&mut input), Some("second"));
    assert_eq!(take_token(&mut input), Some("third"));
    assert_eq!(input.trim_start_matches([' ', '\t']), "rest of it");

    let mut empty = "   \t ";
    assert_eq!(take_token(&mut empty), None);
}

#[test]
fn the_profile_path_is_the_one_the_profile_names() {
    let expected: PathBuf = Profile::in_home(HOME).mcp_config();
    assert!(expected.ends_with("mcp.json"));
}
