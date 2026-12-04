use trogonai_harness_mcp::command_provider::{Display, Outcome};
use trogonai_harness_skills::commands::{InstallResult, Notice};

use super::*;

#[test]
fn retained_mcp_protocol_diagnostics_are_masked_for_terminal_display() {
    let diagnostic = masked_display_diagnostic("authorization: Bearer secret-token".to_owned());
    assert!(!diagnostic.contains("secret-token"));
    assert!(diagnostic.contains("[redacted]"));
}

#[test]
fn mcp_reload_flags_survive_provider_composition() {
    let effect = compose_mcp_outcome(Outcome {
        display: Display::Block("server and tools".to_owned()),
        reload: true,
        report_reload: true,
        authenticate_added: None,
    });
    assert_eq!(effect.display.text(), "server and tools");
    assert!(effect.begin_reload);
    assert!(effect.report_reload);
    assert_eq!(
        mcp_reload_notice(Ok(Some("2 servers, 5 tools"))).body,
        "MCP reloaded.\n2 servers, 5 tools"
    );
    assert_eq!(mcp_reload_notice(Err("connection refused")).tone, NoticeTone::Warning);
}

#[test]
fn one_installed_skill_reloads_then_replays_a_focused_command() {
    let effect = compose_skills_result(SkillsResult::Installed(InstallResult {
        installed: vec!["review".to_owned()],
    }));
    assert_eq!(
        effect,
        SkillsEffect::ReloadAndReplay {
            command: "/skills show review".to_owned(),
            installed: vec!["review".to_owned()],
        }
    );
}

#[test]
fn changing_skill_notices_trigger_reload_without_losing_the_effect() {
    let effect = compose_skills_result(SkillsResult::Notice(Notice::changing("removed")));
    assert_eq!(
        effect,
        SkillsEffect::ReloadAndReplay {
            command: "/skills".to_owned(),
            installed: Vec::new(),
        }
    );
}

#[test]
fn usage_closes_menus_and_deduplicates_inflight_loads() {
    assert_eq!(
        begin_usage_load(true, false),
        UsageLoadEffect {
            close_menu: true,
            schedule_load: true,
        }
    );
    assert!(!begin_usage_load(false, true).schedule_load);
}

#[test]
fn rename_distinguishes_validation_persistence_and_success() {
    let (renamed, redraw) = handle_rename_command(RenameOutcome::Renamed("new title"));
    assert_eq!(renamed.body, "renamed to \"new title\"");
    assert!(redraw);

    let (invalid, redraw) = handle_rename_command(RenameOutcome::Invalid);
    assert_eq!(invalid.body, "title must be printable text");
    assert!(!redraw);

    let (unsaved, redraw) = handle_rename_command(RenameOutcome::NotSaved("DiskFull"));
    assert_eq!(unsaved.tone, NoticeTone::Warning);
    assert!(unsaved.body.contains("not saved (DiskFull)"));
    assert!(redraw);
}

#[test]
fn sandbox_persistence_reports_scope_and_keeps_runtime_failure_explicit() {
    assert_eq!(persist_sandbox_setting().body, "saved to local settings (scope=local)");
    let failed = write_sandbox_persistence_failure("DiskFull");
    assert_eq!(failed.tone, NoticeTone::Warning);
    assert!(failed.body.contains("active for this process"));
    assert!(failed.body.contains("scope=local, error=DiskFull"));
}

#[derive(Default)]
struct ClearHost(Vec<&'static str>);

impl ClearSessionHost for ClearHost {
    type Error = ();

    fn clear_session(&mut self) -> Result<(), Self::Error> {
        self.0.push("clear");
        Ok(())
    }

    fn new_session(&mut self) -> Result<(), Self::Error> {
        self.0.push("new");
        Ok(())
    }

    fn reset_session_surface(&mut self) {
        self.0.push("reset");
    }
}

#[test]
fn clear_orders_durable_clear_before_replacement_and_surface_reset() {
    let mut host = ClearHost::default();
    clear_session_for_clear_command(&mut host).expect("clear succeeds");
    assert_eq!(host.0, ["clear", "new", "reset"]);
}
