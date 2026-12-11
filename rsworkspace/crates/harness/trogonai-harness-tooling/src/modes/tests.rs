use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};

use super::*;

struct Registered(ToolSpec);

#[async_trait(?Send)]
impl Tool for Registered {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }
}

fn name(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a static tool name")
}

fn mode_id(raw: &str) -> ModeId {
    ModeId::new(raw).expect("a static mode id")
}

fn registry(names: &[&str]) -> Registry {
    let mut registry = Registry::new();
    for raw in names {
        registry
            .register(Arc::new(Registered(ToolSpec {
                name: name(raw),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            })))
            .expect("distinct tool names");
    }
    registry
}

fn configured() -> Modes {
    Modes::new(
        mode_id("full"),
        ReadOnlyTools::only([name("inspect")]),
        [
            Mode::new(mode_id("full"), "Full"),
            Mode::new(mode_id("inspect"), "Inspect")
                .reading_only()
                .refusing_with("Inspection mode blocks mutations."),
        ],
    )
}

#[test]
fn initial_mode_prefers_a_matching_default_over_an_earlier_policy_match() {
    let modes = Modes::new(
        mode_id("preferred"),
        ReadOnlyTools::none(),
        [
            Mode::new(mode_id("first"), "First"),
            Mode::new(mode_id("preferred"), "Preferred"),
        ],
    );
    assert_eq!(
        modes.initial_mode(PermissionMode::Ask).unwrap().id(),
        &mode_id("preferred")
    );
}

#[test]
fn initial_mode_uses_the_first_canonical_policy_match_when_the_default_does_not_match() {
    for default in ["auto", "removed"] {
        let modes = Modes::new(
            mode_id(default),
            ReadOnlyTools::none(),
            [
                Mode::new(mode_id("auto"), "Auto").confirming(PermissionMode::Auto),
                Mode::new(mode_id("review"), "Review"),
                Mode::new(mode_id("alternate"), "Alternate"),
            ],
        );
        assert_eq!(
            modes.initial_mode(PermissionMode::Ask).unwrap().id(),
            &mode_id("review")
        );
    }
    let modes = Modes::new(
        mode_id("removed"),
        ReadOnlyTools::none(),
        [
            Mode::new(mode_id("duplicate"), "Canonical auto").confirming(PermissionMode::Auto),
            Mode::new(mode_id("duplicate"), "Shadowed ask"),
            Mode::new(mode_id("review"), "Review"),
        ],
    );
    assert_eq!(
        modes.initial_mode(PermissionMode::Ask).unwrap().id(),
        &mode_id("review")
    );
}

#[test]
fn initial_mode_refuses_unrepresented_permissions_without_falling_back() {
    for modes in [
        Modes::default(),
        Modes::new(
            mode_id("ask"),
            ReadOnlyTools::none(),
            [Mode::new(mode_id("ask"), "Ask")],
        ),
    ] {
        assert_eq!(
            modes.initial_mode(PermissionMode::Yolo),
            Err(UnrepresentedPermissionError(PermissionMode::Yolo))
        );
    }
}

#[test]
fn a_mode_is_found_by_the_id_a_person_switched_to() {
    let modes = Modes::new(
        mode_id("ask"),
        ReadOnlyTools::none(),
        [
            Mode::new(mode_id("ask"), "Ask"),
            Mode::new(mode_id("custom-auto"), "Custom auto").confirming(PermissionMode::Auto),
        ],
    );

    assert_eq!(modes.default_mode(), Some(&mode_id("ask")));
    let found = modes.lookup(&mode_id("custom-auto")).expect("a configured mode");
    assert_eq!(found.name(), "Custom auto");
    assert_eq!(found.permission_mode(), PermissionMode::Auto);
    assert!(modes.lookup(&mode_id("missing")).is_none());
}

#[test]
fn a_mode_that_says_nothing_about_permission_confirms_everything() {
    let mode = Mode::new(mode_id("ask"), "Ask");

    assert_eq!(mode.permission_mode(), PermissionMode::Ask);
    assert_eq!(mode.tool_policy(), ToolPolicy::Full);
    assert_eq!(mode.description(), "");
}

#[test]
fn a_read_only_mode_admits_only_the_tools_that_read() {
    let modes = configured();
    let registry = registry(&["inspect", "mutate"]);

    assert!(modes.admits(&registry, &mode_id("full"), &name("mutate")));
    assert!(modes.admits(&registry, &mode_id("inspect"), &name("inspect")));
    assert!(!modes.admits(&registry, &mode_id("inspect"), &name("mutate")));
}

#[test]
fn an_id_no_mode_answers_to_restricts_nothing() {
    let modes = configured();
    let registry = registry(&["inspect", "mutate"]);

    assert!(modes.admits(&registry, &mode_id("missing"), &name("mutate")));
    assert_eq!(modes.scope(&mode_id("missing")), AdvertisedScope::Everything);
}

#[test]
fn a_name_no_tool_answers_to_is_not_this_modes_to_refuse() {
    let modes = configured();
    let registry = registry(&["inspect", "mutate"]);

    assert!(modes.admits(&registry, &mode_id("inspect"), &name("unregistered")));
    assert!(
        modes
            .denial(&registry, &mode_id("inspect"), &name("unregistered"))
            .is_none()
    );
}

#[test]
fn a_refused_call_is_told_what_the_mode_said() {
    let modes = configured();
    let registry = registry(&["inspect", "mutate"]);

    let denial = modes
        .denial(&registry, &mode_id("inspect"), &name("mutate"))
        .expect("a refusal");
    assert_eq!(denial.tool_name(), &name("mutate"));
    assert_eq!(denial.reason(), "Inspection mode blocks mutations.");
    assert!(modes.denial(&registry, &mode_id("inspect"), &name("inspect")).is_none());
}

#[test]
fn a_mode_that_refused_without_saying_why_says_the_general_thing() {
    let modes = Modes::new(
        mode_id("look"),
        ReadOnlyTools::none(),
        [Mode::new(mode_id("look"), "Look").reading_only()],
    );
    let registry = registry(&["mutate"]);

    let denial = modes
        .denial(&registry, &mode_id("look"), &name("mutate"))
        .expect("a refusal");
    assert_eq!(denial.reason(), DEFAULT_DENIAL_MESSAGE);
}

#[test]
fn what_a_read_only_mode_advertises_is_what_it_admits() {
    let modes = configured();
    let registry = registry(&["inspect", "mutate"]);
    let scope = modes.scope(&mode_id("inspect"));

    for tool in ["inspect", "mutate"] {
        assert_eq!(
            scope.admits(&name(tool)),
            modes.admits(&registry, &mode_id("inspect"), &name(tool)),
            "{tool} was advertised and admitted differently"
        );
    }
}

#[test]
fn a_read_only_mode_over_a_role_that_named_no_reading_tools_offers_nothing() {
    let modes = Modes::new(
        mode_id("look"),
        ReadOnlyTools::none(),
        [Mode::new(mode_id("look"), "Look").reading_only()],
    );
    let registry = registry(&["inspect"]);

    assert_eq!(modes.scope(&mode_id("look")), AdvertisedScope::only(std::iter::empty()));
    assert!(!modes.admits(&registry, &mode_id("look"), &name("inspect")));
}

#[test]
fn a_described_mode_keeps_what_it_was_described_as() {
    let mode = Mode::new(mode_id("plan"), "Plan")
        .described("Think before touching anything")
        .confirming(PermissionMode::Yolo);

    assert_eq!(mode.id(), &mode_id("plan"));
    assert_eq!(mode.description(), "Think before touching anything");
    assert_eq!(mode.permission_mode(), PermissionMode::Yolo);
    assert_eq!(mode.denial_message(), DEFAULT_DENIAL_MESSAGE);
}
