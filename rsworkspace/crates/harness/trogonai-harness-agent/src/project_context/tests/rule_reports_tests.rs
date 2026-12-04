use trogonai_harness_telemetry::{ContextRuleAction, ContextRuleOmission, ContextRuleScope};

use super::*;
use crate::context_rule_report::ContextRuleReport;

fn paths(reports: &[ContextRuleReport]) -> Vec<(&str, &str)> {
    reports
        .iter()
        .map(|report| {
            let action = match report.action {
                ContextRuleAction::Loaded { .. } => "loaded",
                ContextRuleAction::Truncated { .. } => "truncated",
                ContextRuleAction::Omitted(_) => "omitted",
            };
            (report.path.as_str(), action)
        })
        .collect()
}

#[test]
fn every_file_shown_at_turn_start_is_reported_without_naming_the_machine() {
    let context = gather(a_project(), Some(HOME), &[], &ContextLimits::default());

    assert_eq!(
        paths(&context.rule_reports),
        [("~/.trogonai-agent/AGENTS.md", "loaded"), ("AGENTS.md", "loaded")]
    );
    assert_eq!(context.rule_reports[0].scope, Some(ContextRuleScope::Global));
    assert_eq!(context.rule_reports[1].scope, Some(ContextRuleScope::Workspace));
    let ContextRuleAction::Loaded { revision, bytes } = &context.rule_reports[1].action else {
        unreachable!("the project rule was shown whole");
    };
    assert_eq!(revision.len(), 64, "a SHA-256 in hex: {revision}");
    assert_eq!(
        *bytes,
        "Run the tests before pushing.".len() as u64,
        "the file's text, no markup"
    );
    assert!(
        context
            .rule_reports
            .iter()
            .all(|report| !report.path.contains("/home/dev")),
        "{:?}",
        context.rule_reports
    );
}

#[test]
fn a_file_cut_short_reports_what_it_held() {
    let files = MemoryFileSystem::new().with_file("/home/dev/repo/AGENTS.md", "first line kept\nsecond line dropped\n");

    let context = gather(files, None, &[], &small_file_limit(20));

    assert_eq!(
        paths(&context.rule_reports),
        [("AGENTS.md", "truncated"), ("HOME", "omitted")],
        "with no home, the global rules are reported left out"
    );
    let ContextRuleAction::Truncated {
        observed_bytes, bytes, ..
    } = &context.rule_reports[0].action
    else {
        unreachable!("the rule was cut");
    };
    assert_eq!(*observed_bytes, 36);
    assert!(*bytes < *observed_bytes, "only the file's own text counts: {bytes}");
}

#[test]
fn a_file_left_out_reports_why() {
    let files = MemoryFileSystem::new()
        .with_file("/elsewhere/rules.md", "Rules from somewhere else.\n")
        .with_link("/home/dev/repo/AGENTS.md", "/elsewhere/rules.md");

    let context = gather(files, None, &[], &ContextLimits::default());

    assert_eq!(
        context.rule_reports[0],
        ContextRuleReport {
            source: "/home/dev/repo/AGENTS.md".to_owned(),
            path: "AGENTS.md".to_owned(),
            scope: None,
            action: ContextRuleAction::Omitted(ContextRuleOmission::Symlink),
        }
    );
}

#[test]
fn a_later_pass_reports_only_the_rule_a_tool_target_brought_in() {
    let files = a_project().with_file("/home/dev/repo/crates/AGENTS.md", "Crate rule.\n");
    let provider = provider(files, Some(HOME));

    let context = block_on(provider.select_applicable_project_context(&LaterContextInput {
        prior_revisions: &[],
        delivered_revisions: &[],
        turn: crate::context_contract::ContextTurnId::scoped("project-context-test", 4),
        workspace_root: Path::new(ROOT),
        access_scope: None,
        targets: &[target("/home/dev/repo/crates/lex.rs", TargetEntryKind::File)],
        delivered_sources: &[],
        evaluated_endpoints: &[],
        context_limits: &ContextLimits::default(),
    }));

    assert_eq!(paths(&context.rule_reports), [("crates/AGENTS.md", "loaded")]);
    assert_eq!(context.rule_reports[0].scope, Some(ContextRuleScope::Subtree));
}

#[test]
fn a_rule_dropped_for_the_total_limit_does_not_make_a_later_pass_deliver_again() {
    let files = MemoryFileSystem::new()
        .with_directory("/home/dev/repo")
        .with_file("/home/dev/repo/crates/AGENTS.md", "c".repeat(700))
        .with_file("/home/dev/repo/crates/lex/AGENTS.md", "l".repeat(700));
    let mut limits = ContextLimits::default();
    limits.set(
        Name::ProjectInstructionsTotalBytes,
        Resolved {
            limit: Limit::Bytes(1200),
            source: LimitSource::CommandLine,
        },
    );
    let provider = provider(files, Some(HOME));
    let targets = [target("/home/dev/repo/crates/lex/token.rs", TargetEntryKind::File)];
    let select = |delivered: &[trogonai_harness_types::context_note::ContextSourceStamp]| {
        block_on(provider.select_applicable_project_context(&LaterContextInput {
            prior_revisions: &[],
            delivered_revisions: delivered,
            turn: crate::context_contract::ContextTurnId::scoped("project-context-test", 4),
            workspace_root: Path::new(ROOT),
            access_scope: None,
            targets: &targets,
            delivered_sources: &[],
            evaluated_endpoints: &[],
            context_limits: &limits,
        }))
    };

    let first = select(&[]);
    assert!(
        first
            .rule_reports
            .iter()
            .any(|report| report.action == ContextRuleAction::Omitted(ContextRuleOmission::TotalLimit)),
        "{:?}",
        first.rule_reports
    );
    let again = select(&first.source_stamps);

    assert_eq!(again.content, None, "everything that fit was already shown");
}

#[test]
fn a_global_rule_under_a_linked_home_still_starts_at_home() {
    let files = MemoryFileSystem::new()
        .with_file("/data/dev/.trogonai-agent/AGENTS.md", "Always sign your commits.\n")
        .with_file("/data/dev/repo/AGENTS.md", "Run the tests before pushing.\n")
        .with_link("/home/dev", "/data/dev");

    let context = gather(files, Some(HOME), &[], &ContextLimits::default());

    assert_eq!(
        paths(&context.rule_reports)[0],
        ("~/.trogonai-agent/AGENTS.md", "loaded"),
        "{:?}",
        context.rule_reports
    );
}
