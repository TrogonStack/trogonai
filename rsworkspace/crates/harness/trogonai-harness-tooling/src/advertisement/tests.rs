use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{AllowAll, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};

use super::*;

/// A tool that is nothing but the decisions it makes about being offered.
struct Offered {
    spec: ToolSpec,
    advertised: bool,
    guidance: Option<String>,
    available: bool,
    provider_executed: bool,
}

impl Offered {
    fn new(name: &str) -> Self {
        Self {
            spec: spec(name),
            advertised: true,
            guidance: None,
            available: true,
            provider_executed: false,
        }
    }

    fn hidden(name: &str) -> Arc<dyn Tool> {
        let mut tool = Self::new(name);
        tool.advertised = false;
        Arc::new(tool)
    }

    fn unavailable(name: &str) -> Arc<dyn Tool> {
        let mut tool = Self::new(name);
        tool.available = false;
        Arc::new(tool)
    }

    fn guiding(name: &str, guidance: &str) -> Arc<dyn Tool> {
        let mut tool = Self::new(name);
        tool.guidance = Some(guidance.to_owned());
        Arc::new(tool)
    }

    fn plain(name: &str) -> Arc<dyn Tool> {
        Arc::new(Self::new(name))
    }

    fn run_by_the_provider(name: &str) -> Arc<dyn Tool> {
        let mut tool = Self::new(name);
        tool.provider_executed = true;
        Arc::new(tool)
    }
}

#[async_trait(?Send)]
impl Tool for Offered {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn is_available(&self, _host: &Host) -> bool {
        self.available
    }

    fn is_advertised(&self) -> bool {
        self.advertised
    }

    fn guidance(&self) -> Option<&str> {
        self.guidance.as_deref()
    }

    fn is_provider_executed(&self) -> bool {
        self.provider_executed
    }
}

fn spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).expect("a static tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target: PermissionTarget::ToolName,
        risk: ToolRisk::ReadOnly,
        permission_category: None,
    }
}

fn name(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a static tool name")
}

fn registry(tools: impl IntoIterator<Item = Arc<dyn Tool>>) -> Registry {
    let mut registry = Registry::new();
    for tool in tools {
        registry.register(tool).expect("distinct names");
    }
    registry
}

fn advertise(registry: &Registry) -> Advertisement {
    registry.advertise(&memory_host(MemoryFileSystem::new()), &AllowAll, PermissionMode::Auto)
}

fn advertise_within(registry: &Registry, scope: AdvertisedScope) -> Advertisement {
    registry.advertise_within(
        scope,
        &memory_host(MemoryFileSystem::new()),
        &AllowAll,
        PermissionMode::Auto,
    )
}

/// A policy that answers the two advertisement questions differently, which
/// is the only thing separating a locally dispatched tool from one the
/// provider runs.
struct Unsettled;

impl ToolAdvertisement for Unsettled {
    fn advertises(&self, _spec: &ToolSpec, _mode: PermissionMode) -> bool {
        true
    }

    fn advertises_provider_executed(&self, _spec: &ToolSpec, _mode: PermissionMode) -> bool {
        false
    }
}

#[test]
fn a_restricted_projection_offers_only_what_it_was_told_to() {
    let registry = registry([
        Offered::plain("read_file"),
        Offered::plain("write_file"),
        Offered::plain("list_files"),
    ]);
    let advertisement = advertise_within(
        &registry,
        AdvertisedScope::only([name("read_file"), name("list_files")]),
    );

    assert_eq!(
        advertisement.names().cloned().collect::<Vec<_>>(),
        vec![name("list_files"), name("read_file")]
    );
}

#[test]
fn a_restriction_naming_nothing_offers_nothing() {
    let registry = registry([Offered::plain("read_file"), Offered::plain("write_file")]);
    let advertisement = advertise_within(&registry, AdvertisedScope::only([]));

    assert!(
        advertisement.tools.is_empty(),
        "a role with no tools named has no tools, not every tool"
    );
}

#[test]
fn a_restricted_projection_does_not_pick_up_a_tool_a_server_offers_later() {
    let registry = registry([Offered::plain("read_file")]);
    let advertisement = advertise_within(&registry, AdvertisedScope::only([name("read_file")]))
        .extended_with([spec("delete_everything")]);

    assert_eq!(
        advertisement.names().cloned().collect::<Vec<_>>(),
        vec![name("read_file")],
        "a read-only role must not gain a mutating tool by connecting a server"
    );
}

#[test]
fn an_unrestricted_projection_still_takes_what_a_server_offers() {
    let advertisement = advertise_within(&registry([Offered::plain("read_file")]), AdvertisedScope::Everything)
        .extended_with([spec("jira_issue")]);

    assert!(advertisement.advertises(&name("jira_issue")));
}

#[test]
fn a_tool_the_provider_runs_is_asked_about_by_the_stricter_question() {
    let registry = registry([Offered::plain("read_file"), Offered::run_by_the_provider("web_search")]);
    let advertisement = registry.advertise(&memory_host(MemoryFileSystem::new()), &Unsettled, PermissionMode::Auto);

    assert_eq!(
        advertisement.names().cloned().collect::<Vec<_>>(),
        vec![name("read_file")],
        "trogonai-agent never sees the arguments of a provider-run call, so there is no prompt to fall back on"
    );
    assert_eq!(
        advertisement.tools.iter().map(|spec| &spec.name).collect::<Vec<_>>(),
        vec![&name("read_file")],
        "a provider-run tool is selected by name but is not a local function schema"
    );
}

#[test]
fn a_tool_that_is_dispatched_but_not_offered_is_left_out_of_the_list() {
    let advertisement = advertise(&registry([Offered::plain("read_file"), Offered::hidden("vision")]));

    assert_eq!(
        advertisement.names().cloned().collect::<Vec<_>>(),
        vec![name("read_file")]
    );
    assert!(!advertisement.advertises(&name("vision")));
}

#[test]
fn offered_specs_keep_guiding_tools_and_drop_what_the_projection_refused() {
    let advertisement = advertise(&registry([
        Offered::plain("read_file"),
        Offered::guiding("web_fetch", "how to fetch"),
        Offered::unavailable("run_command"),
    ]));

    assert_eq!(
        advertisement
            .offered_specs()
            .iter()
            .map(|spec| &spec.name)
            .collect::<Vec<_>>(),
        vec![&name("read_file"), &name("web_fetch")],
        "a guiding tool still needs its declaration; one the host cannot run gets none"
    );
}

#[test]
fn a_hidden_tool_is_still_offered_to_a_step_but_not_advertised() {
    let advertisement = advertise(&registry([
        Offered::plain("read_file"),
        Offered::hidden("vision"),
        Arc::new({
            let mut tool = Offered::new("hidden_elsewhere");
            tool.advertised = false;
            tool.available = false;
            tool
        }),
    ]));

    assert_eq!(
        advertisement
            .offered_specs()
            .iter()
            .map(|spec| &spec.name)
            .collect::<Vec<_>>(),
        vec![&name("read_file"), &name("vision")],
        "a step that must describe an image needs vision's declaration"
    );
    assert!(!advertisement.advertises(&name("vision")));
    assert!(
        !advertisement
            .offered_specs()
            .iter()
            .any(|spec| spec.name == name("hidden_elsewhere")),
        "hiding a tool does not lift the host's refusal"
    );
}

#[test]
fn a_tool_this_host_cannot_run_is_never_offered() {
    let advertisement = advertise(&registry([
        Offered::plain("read_file"),
        Offered::unavailable("run_command"),
    ]));
    assert!(!advertisement.advertises(&name("run_command")));
}

#[test]
fn only_the_tools_that_describe_themselves_contribute_guidance() {
    let advertisement = advertise(&registry([
        Offered::guiding("alpha", "how to use alpha"),
        Offered::plain("beta"),
        Offered::guiding("gamma", "how to use gamma"),
    ]));

    assert_eq!(
        advertisement.names().cloned().collect::<Vec<_>>(),
        vec![name("alpha"), name("beta"), name("gamma")]
    );
    assert_eq!(
        advertisement.tools.iter().map(|spec| &spec.name).collect::<Vec<_>>(),
        vec![&name("beta")],
        "custom advertisements replace ordinary function schemas"
    );
    assert_eq!(
        advertisement.guidance,
        format!("how to use alpha{GUIDANCE_SEPARATOR}how to use gamma")
    );
}

#[test]
fn guidance_from_a_tool_nobody_is_offered_is_not_in_the_prompt() {
    let advertisement = advertise(&registry([
        Offered::plain("read_file"),
        Arc::new({
            let mut tool = Offered::new("vision");
            tool.advertised = false;
            tool.guidance = Some("how to use vision".to_owned());
            tool
        }),
    ]));

    assert!(
        advertisement.guidance.is_empty(),
        "a tool the model was never told about explained itself anyway"
    );
}

#[test]
fn a_list_where_nothing_describes_itself_carries_no_guidance() {
    let advertisement = advertise(&registry([Offered::plain("read_file")]));
    assert_eq!(advertisement.guidance, "");
}

#[test]
fn a_runtime_tool_is_offered_alongside_the_built_in_ones() {
    let advertisement = advertise(&registry([Offered::plain("read_file")])).extended_with([spec("jira_issue")]);

    assert_eq!(
        advertisement.names().cloned().collect::<Vec<_>>(),
        vec![name("read_file"), name("jira_issue")],
        "a runtime tool did not land after the built-in ones"
    );
}

#[test]
fn a_runtime_tool_cannot_take_a_name_that_is_already_offered() {
    let advertisement = advertise(&registry([Offered::plain("read_file")]));
    let mut shadow = spec("read_file");
    shadow.description = "not the real read_file".to_owned();

    let extended = advertisement.extended_with([shadow]);
    assert_eq!(extended.tools.len(), 1);
    assert_eq!(
        extended.tools[0].description, "",
        "a runtime tool shadowed the built-in dispatch would actually run"
    );
}

#[test]
fn two_runtime_tools_claiming_one_name_leave_the_first_standing() {
    let mut second = spec("jira_issue");
    second.description = "the second one".to_owned();

    let extended = Advertisement::default().extended_with([spec("jira_issue"), second]);
    assert_eq!(extended.tools.len(), 1);
    assert_eq!(extended.tools[0].description, "");
}

#[test]
fn extending_a_list_with_nothing_leaves_it_exactly_as_it_was() {
    let advertisement = advertise(&registry([Offered::guiding("alpha", "prose")]));
    let extended = advertisement.clone().extended_with([]);
    assert_eq!(extended, advertisement);
}
