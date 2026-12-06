use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_commands::{SlashCatalogEntry, SlashKind, SlashPresentationCategory, SlashSpec};
use trogonai_harness_gateway::{GatewayMetadata, ModelFeatures, Reasoning, ReasoningEfforts};
use trogonai_harness_host::{FileSystem, memory::MemoryFileSystem};
use trogonai_harness_skills::{SkillName, SkillSource};
use trogonai_harness_types::EffortName;
use trogonai_harness_workspace::{WorkspaceAccess, WorkspaceRoot};

use super::*;

const SLASH_SPECS: [SlashSpec; 2] = [
    SlashSpec::new(SlashKind::Help, "/help").listed(SlashCatalogEntry::new(
        "/help",
        "Show help",
        SlashPresentationCategory::General,
    )),
    SlashSpec::new(SlashKind::Models, "/models").listed(SlashCatalogEntry::new(
        "/models",
        "List models",
        SlashPresentationCategory::Model,
    )),
];

fn skill(name: &str, description: &str, source: SkillSource) -> Skill {
    Skill::new(
        SkillName::new(name).expect("a valid test skill name"),
        description.to_owned(),
        PathBuf::from(format!("/skills/{name}")),
        source,
    )
}

fn completion_runtime<'a>(skills: &'a [Skill], available_inline_cells: usize) -> CompletionRuntime<'a> {
    CompletionRuntime::new(
        SlashRegistry::new(&SLASH_SPECS),
        skills,
        CompletionSurface::idle(available_inline_cells),
    )
}

fn editor_holding(text: &str) -> Editor {
    let mut editor = Editor::new();
    editor.composer_mut().set_text(text);
    editor
}

#[test]
fn inline_slash_completion_uses_one_visibility_and_acceptance_path() {
    let tracer = Tracer::disabled();
    let runtime = completion_runtime(&[], 1);
    let mut editor = editor_holding("explain /he");

    assert_eq!(
        runtime
            .visible_inline_completion(&editor)
            .expect("help continues the query")
            .suffix(),
        "lp"
    );
    assert_eq!(
        runtime
            .autocomplete_inline_completion(&mut editor, &tracer, "explain /he".len())
            .expect("the observed range remains valid"),
        CompletionAcceptance::LimitExceeded
    );
    assert_eq!(editor.composer().text(), "explain /he");
    assert_eq!(
        runtime
            .autocomplete_inline_completion(&mut editor, &tracer, 4096)
            .expect("the observed range remains valid"),
        CompletionAcceptance::Accepted
    );
    assert_eq!(editor.composer().text(), "explain /help");
}

#[test]
fn an_inline_suffix_needs_room_for_its_first_display_unit() {
    let editor = editor_holding("explain /he");

    assert!(
        completion_runtime(&[], 0)
            .visible_inline_slash_completion(&editor)
            .is_none()
    );
    assert_eq!(
        completion_runtime(&[], 1)
            .visible_inline_slash_completion(&editor)
            .expect("the first l fits")
            .suffix,
        "lp"
    );
}

#[test]
fn root_slash_candidates_rank_commands_before_matching_skills() {
    let skills = [
        skill("metadata-first", "zig workflow", SkillSource::GlobalTrogonai),
        skill("zig-best-practices", "guidance", SkillSource::GlobalCodex),
    ];
    let runtime = completion_runtime(&skills, 80);
    let editor = editor_holding("/zig");
    let candidates = runtime.slash_completion_candidates(&editor);

    assert_eq!(candidates.len(), 2);
    assert!(matches!(
        candidates[0],
        CompletionCandidate::Skill(skill) if skill.name().as_str() == "zig-best-practices"
    ));
    assert!(matches!(
        candidates[1],
        CompletionCandidate::Skill(skill) if skill.name().as_str() == "metadata-first"
    ));

    let commands = runtime.slash_completion_candidates(&editor_holding("/mo"));
    assert!(matches!(commands[0], CompletionCandidate::Slash("/models")));
}

#[test]
fn a_zero_candidate_root_query_remains_dismissible() {
    let runtime = completion_runtime(&[], 80);
    let mut editor = editor_holding("/hezzzzz");

    assert_eq!(runtime.visible_slash_completion_count(&editor), 0);
    assert_eq!(
        runtime.slash_picker_submission(&editor),
        SlashPicker::Active {
            candidate_count: 0,
            visible_completion_count: 0,
            selected_index: 0,
        }
    );
    assert!(runtime.dismiss_visible_inline_picker(&mut editor));
    assert_eq!(runtime.slash_picker_submission(&editor), SlashPicker::Dismissed);
    assert!(editor.pickers().is_inline_picker_dismissed(InlinePickerKind::Slash));
    assert!(!runtime.dismiss_visible_inline_picker(&mut editor));
}

#[test]
fn accepting_a_skill_binds_the_full_token_and_respects_the_limit() {
    let tracer = Tracer::disabled();
    let skills = [skill("managed-menu", "", SkillSource::GlobalTrogonai)];
    let runtime = completion_runtime(&skills, 80);
    let mut editor = editor_holding("use $man");

    assert_eq!(
        runtime
            .autocomplete_inline_completion(&mut editor, &tracer, "use $man".len())
            .expect("the observed range remains valid"),
        CompletionAcceptance::LimitExceeded
    );
    assert!(editor.entities().skills().is_empty());

    assert_eq!(
        runtime
            .autocomplete_inline_completion(&mut editor, &tracer, 4096)
            .expect("the observed range remains valid"),
        CompletionAcceptance::Accepted
    );
    assert_eq!(editor.composer().text(), "use $managed-menu ");
    assert_eq!(editor.entities().skills().len(), 1);
    assert_eq!(editor.entities().skills()[0].name(), "managed-menu");
}

#[test]
fn file_picker_drills_into_a_directory_and_accepts_the_file() {
    for (directory_query, file_query) in [("@./space", "item"), ("@./spcdr", "itm")] {
        block_on(async {
            let files: Arc<dyn FileSystem> = Arc::new(
                MemoryFileSystem::new()
                    .with_directory("/w")
                    .with_directory("/w/space dir")
                    .with_file("/w/space dir/item.txt", "inside"),
            );
            let mut workspace = WorkspaceRuntime::new(
                WorkspaceRoot::new("/w").expect("an absolute root"),
                WorkspaceAccess::empty(false),
                files,
                false,
            );
            let tracer = Tracer::disabled();
            let runtime = completion_runtime(&[], 80);
            let mut editor = editor_holding(directory_query);

            assert_eq!(
                runtime
                    .autocomplete_file_picker_selection(&mut editor, &mut workspace, &tracer, None, 4096,)
                    .await,
                CompletionAcceptance::Accepted
            );
            assert_eq!(editor.composer().text(), "@\"./space dir/");

            editor.insert(&tracer, file_query, PickerPolicy::Preserve);
            assert_eq!(
                runtime
                    .autocomplete_file_picker_selection(&mut editor, &mut workspace, &tracer, None, 4096,)
                    .await,
                CompletionAcceptance::Accepted
            );
            assert_eq!(editor.composer().text(), "@\"./space dir/item.txt\" ");
            assert!(editor.pickers().active_file_picker_query(editor.composer()).is_none());
        });
    }
}

#[derive(Debug)]
struct Picker {
    active: bool,
    count: usize,
    selected: usize,
    window_start: usize,
    move_calls: usize,
    sync_calls: usize,
}

impl Picker {
    fn active(count: usize) -> Self {
        Self {
            active: true,
            count,
            selected: 0,
            window_start: 5,
            move_calls: 0,
            sync_calls: 0,
        }
    }
}

impl SessionPicker for Picker {
    fn is_active(&self) -> bool {
        self.active
    }

    fn item_count(&self) -> usize {
        self.count
    }

    fn move_visible(&mut self, step: MenuStep, visible_items: u16) -> bool {
        self.move_calls += 1;
        let Some(next) = step.wrapping_from(self.selected, self.count) else {
            return false;
        };
        self.selected = next;
        self.window_start = Window::scrolled_to(self.window_start, self.count, next, visible_items).start();
        true
    }

    fn reset_window_start(&mut self) {
        self.window_start = 0;
    }

    fn sync_window_start(&mut self, visible_items: u16) {
        self.sync_calls += 1;
        self.window_start = Window::scrolled_to(self.window_start, self.count, self.selected, visible_items).start();
    }
}

#[test]
fn streaming_keeps_session_picker_navigation_from_crossing_the_contract() {
    let mut picker = Picker::active(8);

    assert!(!route_session_picker_move(&mut picker, true, MenuStep::Next, 4));
    assert_eq!(picker.move_calls, 0);
}

#[test]
fn session_picker_navigation_preserves_the_implementors_paging_side_effects() {
    let mut picker = Picker::active(8);

    assert!(route_session_picker_move(&mut picker, false, MenuStep::Next, 4));
    assert_eq!(picker.move_calls, 1);
    assert_eq!(picker.selected, 1);
}

#[test]
fn an_empty_session_page_resets_its_stale_window() {
    let mut picker = Picker::active(0);

    sync_session_picker_window_start(&mut picker, 4);

    assert_eq!(picker.window_start, 0);
    assert_eq!(picker.sync_calls, 0);
}

#[test]
fn a_loaded_session_page_syncs_the_selected_row_into_view() {
    let mut picker = Picker::active(12);
    picker.selected = 10;

    sync_session_picker_window_start(&mut picker, 4);

    assert_eq!(picker.window_start, 7);
    assert_eq!(picker.sync_calls, 1);
}

#[test]
fn completion_navigation_wraps_and_scrolls_only_when_needed() {
    let mut highlight = Highlight::new(0, 0);

    navigate_picker_options(&mut highlight, 8, MenuStep::Previous);
    assert_eq!(highlight, Highlight::new(7, 2));

    navigate_picker_options(&mut highlight, 8, MenuStep::Next);
    assert_eq!(highlight, Highlight::new(0, 0));
}

#[test]
fn completion_navigation_scrolls_within_the_rows_the_picker_painted() {
    let mut highlight = Highlight::new(0, 0);
    for _ in 0..9 {
        navigate_picker_options_within(&mut highlight, 12, MenuStep::Next, 10);
    }
    assert_eq!(highlight, Highlight::new(9, 0));

    navigate_picker_options_within(&mut highlight, 12, MenuStep::Next, 10);
    assert_eq!(highlight, Highlight::new(10, 1));

    navigate_picker_options_within(&mut highlight, 12, MenuStep::Previous, 10);
    assert_eq!(highlight, Highlight::new(9, 1));

    let mut shorter = Highlight::new(0, 0);
    for _ in 0..9 {
        navigate_picker_options_within(&mut shorter, 12, MenuStep::Next, 6);
    }
    assert_eq!(shorter, Highlight::new(9, 4));
}

#[derive(Debug)]
struct Models {
    ids: Vec<ModelId>,
    current: ModelId,
    loading: bool,
}

impl ModelPickerCatalog for Models {
    fn model_completions(&self, query: &str, limit: usize) -> Vec<ModelId> {
        self.ids
            .iter()
            .filter(|model| contains_ignore_ascii_case(model.as_str(), query))
            .take(limit)
            .cloned()
            .collect()
    }

    fn current_model(&self) -> Option<&ModelId> {
        Some(&self.current)
    }

    fn is_loading(&self) -> bool {
        self.loading
    }

    fn capabilities(&self, model: &ModelId) -> Capabilities {
        if model.as_str() != "provider/smart" {
            return Capabilities::for_model(model.as_str());
        }
        Capabilities::resolve(
            model.as_str(),
            Some(&GatewayMetadata {
                reasoning: Reasoning::declared(
                    true,
                    ReasoningEfforts::new([ReasoningEffort::Named(EffortName::new("high").expect("a valid effort"))]),
                ),
                features: ModelFeatures {
                    fast_mode: true,
                    ..ModelFeatures::default()
                },
                ..GatewayMetadata::default()
            }),
        )
    }
}

#[derive(Debug)]
struct ModelHost {
    selected: Option<(ModelId, ReasoningEffort, bool)>,
    renders: usize,
}

impl ModelPickerHost for ModelHost {
    type Error = Infallible;

    fn current_effort(&self) -> ReasoningEffort {
        ReasoningEffort::Auto
    }

    fn current_fast_mode(&self) -> bool {
        false
    }

    fn select_model(&mut self, model: ModelId, effort: ReasoningEffort, fast_mode: bool) -> Result<(), Self::Error> {
        self.selected = Some((model, effort, fast_mode));
        Ok(())
    }

    fn request_footer_render(&mut self) {
        self.renders += 1;
    }
}

fn model(raw: &str) -> ModelId {
    ModelId::new(raw).expect("a valid test model")
}

#[test]
fn current_model_anchor_adds_and_selects_an_omitted_catalog_row() {
    let runtime = completion_runtime(&[], 80);
    let catalog = Models {
        ids: vec![model("provider/other")],
        current: model("provider/current"),
        loading: false,
    };
    let mut editor = Editor::new();
    let mut host = ModelHost {
        selected: None,
        renders: 0,
    };

    runtime.open_current_model_picker(&mut editor, &Tracer::disabled(), &mut host);
    let projection = runtime.presentation(&editor, &catalog);

    assert_eq!(
        projection.models.iter().map(ModelId::as_str).collect::<Vec<_>>(),
        ["provider/other", "provider/current"]
    );
    assert_eq!(projection.model_index, 1);
    assert_eq!(host.renders, 1);
}

#[test]
fn model_picker_commits_effort_and_fast_only_after_all_supported_stages() {
    let runtime = completion_runtime(&[], 80);
    let catalog = Models {
        ids: vec![model("provider/smart")],
        current: model("provider/smart"),
        loading: false,
    };
    let tracer = Tracer::disabled();
    let mut editor = editor_holding("/model provider/smart");
    let mut host = ModelHost {
        selected: None,
        renders: 0,
    };

    assert!(
        runtime
            .submit_model_picker(&mut editor, &tracer, &catalog, &mut host)
            .expect("infallible host")
    );
    assert_eq!(editor.pickers().stage(), ModelPickerStage::Effort);
    assert!(host.selected.is_none());

    assert!(
        runtime
            .submit_model_picker(&mut editor, &tracer, &catalog, &mut host)
            .expect("infallible host")
    );
    assert_eq!(editor.pickers().stage(), ModelPickerStage::Fast);

    assert!(
        runtime
            .submit_model_picker(&mut editor, &tracer, &catalog, &mut host)
            .expect("infallible host")
    );
    let (selected, effort, fast) = host.selected.expect("the last stage commits");
    assert_eq!(selected.as_str(), "provider/smart");
    assert_eq!(effort, ReasoningEffort::Auto);
    assert!(fast);
    assert!(editor.composer().text().is_empty());
}

#[derive(Debug, Default)]
struct Routing {
    calls: Vec<&'static str>,
    auth_owns: bool,
    history_active: bool,
    cursor: usize,
    len: usize,
}

impl CompletionRoutingHost for Routing {
    type Error = Infallible;

    fn reset_vertical_navigation(&mut self) {
        self.calls.push("reset");
    }

    fn route_settings_menu(&mut self, _delta: i32) -> bool {
        self.calls.push("settings");
        false
    }

    fn route_help_menu(&mut self, _delta: i32) -> bool {
        self.calls.push("help");
        false
    }

    fn route_model_menu(&mut self, _delta: i32) -> bool {
        self.calls.push("model-menu");
        false
    }

    fn route_auth_picker(&mut self, _delta: i32) -> bool {
        self.calls.push("auth");
        self.auth_owns
    }

    fn route_skills_menu(&mut self, _delta: i32) -> bool {
        self.calls.push("skills");
        false
    }

    fn route_session_picker(&mut self, _delta: i32) -> bool {
        self.calls.push("session");
        false
    }

    fn route_file_picker(&mut self, _delta: i32) -> bool {
        self.calls.push("file");
        false
    }

    fn has_model_query(&self) -> bool {
        false
    }

    fn move_model_picker(&mut self, _delta: i32) {
        self.calls.push("model");
    }

    fn streaming_bare_model_command(&self) -> bool {
        false
    }

    fn route_slash_completion(&mut self, _delta: i32) -> bool {
        self.calls.push("slash");
        false
    }

    fn prompt_history_active(&self) -> bool {
        self.history_active
    }

    fn composer_cursor(&self) -> usize {
        self.cursor
    }

    fn composer_len(&self) -> usize {
        self.len
    }

    fn move_to_draft_start(&mut self) {
        self.calls.push("start");
    }

    fn move_to_draft_end(&mut self) {
        self.calls.push("end");
    }

    fn navigate_prompt_history(&mut self, _step: MenuStep) -> Result<(), Self::Error> {
        self.calls.push("history");
        Ok(())
    }
}

#[test]
fn menu_routing_stops_at_the_first_owner_in_contract_order() {
    let mut routing = Routing {
        auth_owns: true,
        ..Routing::default()
    };

    assert!(route_non_slash_picker_move(&mut routing, 1));
    assert_eq!(routing.calls, ["settings", "help", "model-menu", "auth"]);
}

#[test]
fn modified_vertical_moves_to_a_boundary_before_entering_history() {
    let mut routing = Routing {
        cursor: 3,
        len: 8,
        ..Routing::default()
    };

    route_modified_history(&mut routing, VerticalDirection::Up).expect("infallible history");

    assert_eq!(routing.calls.last(), Some(&"start"));
    assert!(!routing.calls.contains(&"history"));
}
