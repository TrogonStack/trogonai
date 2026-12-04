use std::path::PathBuf;

use super::*;
use crate::contract::SkillSource;
use crate::skill::SkillName;

fn skill(name: &str, path: &str) -> Skill {
    Skill::new(
        SkillName::new(name).expect("a name a test wrote"),
        String::from("Does a thing."),
        PathBuf::from(path),
        SkillSource::WorkspaceShared,
    )
}

fn binding<'a>(name: &'a str, path: &'a Path) -> ExplicitBinding<'a> {
    ExplicitBinding { name, path }
}

fn named<'a>(plan: &'a [ExplicitBinding<'a>]) -> Vec<&'a str> {
    plan.iter().map(|binding| binding.name).collect()
}

fn body(name: &str, _path: &Path) -> SkillExecution {
    SkillExecution::Loaded(SkillOutput {
        model_output: format!(
            "<skill_content name=\"{name}\" resource=\"SKILL.md\" complete=\"true\">\nbody\n</skill_content>"
        ),
        ..SkillOutput::default()
    })
}

#[test]
fn a_prompt_asking_for_nothing_loads_nothing() {
    let skills = [skill("deploy", "/a/deploy")];
    assert!(explicit_binding_plan(&skills, "hello", &[]).is_empty());
}

#[test]
fn a_skill_the_caller_named_is_loaded_before_one_the_prompt_matched() {
    let skills = [skill("deploy", "/a/deploy"), skill("review", "/a/review")];
    let review = PathBuf::from("/a/review");
    let plan = explicit_binding_plan(&skills, "use the deploy skill", &[binding("review", &review)]);
    assert_eq!(named(&plan), ["review", "deploy"]);
}

#[test]
fn a_place_reached_two_ways_is_still_read_once() {
    let skills = [skill("deploy", "/a/deploy")];
    let deploy = PathBuf::from("/a/deploy");
    let plan = explicit_binding_plan(
        &skills,
        "use the deploy skill",
        &[binding("deploy", &deploy), binding("deploy", &deploy)],
    );
    assert_eq!(named(&plan), ["deploy"]);
}

#[test]
fn two_skills_of_one_name_in_two_roots_are_both_kept() {
    let skills = [skill("deploy", "/a/deploy"), skill("deploy", "/b/deploy")];
    let first = PathBuf::from("/a/deploy");
    let second = PathBuf::from("/b/deploy");
    let plan = explicit_binding_plan(&skills, "", &[binding("deploy", &first), binding("deploy", &second)]);
    assert_eq!(plan.len(), 2, "{plan:?}");
}

#[test]
fn a_query_that_loads_nothing_contributes_no_section_at_all() {
    let section = explicit_prompt_section(Catalog::default(), "hello", &[], body);
    assert_eq!(section, ExplicitPromptSection::default());
}

#[test]
fn every_loaded_skill_lands_under_one_heading_on_its_own_line() {
    let skills = [skill("deploy", "/a/deploy"), skill("review", "/a/review")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };
    let deploy = PathBuf::from("/a/deploy");
    let review = PathBuf::from("/a/review");
    let section = explicit_prompt_section(
        catalog,
        "",
        &[binding("deploy", &deploy), binding("review", &review)],
        body,
    );
    assert_eq!(
        section.text,
        "Explicitly invoked skill content for this query:\n\
             Use every successfully loaded skill for this query. Report blocked or ambiguous requests.\n\
             Follow each skill's complete instructions and required resources before substantive work.\n\
             If a skill cannot be followed, state the blocker instead of silently substituting another workflow.\n\
             <skill_content name=\"deploy\" resource=\"SKILL.md\" complete=\"true\">\nbody\n</skill_content>\n\
             <skill_content name=\"review\" resource=\"SKILL.md\" complete=\"true\">\nbody\n</skill_content>\n"
    );
    assert_eq!(section.notice, None);
    assert_eq!(
        section.load_notice.as_ref().map(|notice| notice.body.as_str()),
        Some("2 requested skills loaded\n├ Loaded skill deploy\n└ Loaded skill review")
    );
}

#[test]
fn a_skill_that_would_not_load_still_says_so_where_it_would_have_been() {
    let skills = [skill("deploy", "/a/deploy")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };
    let section = explicit_prompt_section(catalog, "use the deploy skill", &[], |_, _| {
        SkillExecution::Failure(SkillOutput {
            model_output: String::from("Skill \"deploy\" not found."),
            ..SkillOutput::default()
        })
    });
    assert!(section.text.contains("Skill \"deploy\" not found."), "{section:?}");
    let notice = section.load_notice.as_ref().expect("a requested load has a status");
    assert_eq!(notice.tone, NoticeTone::Warning);
    assert!(
        notice
            .body
            .contains("Requested skills · 0 loaded · 1 failed (ctrl+o for details)"),
        "{notice:?}"
    );
    assert!(notice.body.contains("Could not load deploy"));
    assert!(
        section
            .load_details
            .as_deref()
            .is_some_and(|details| details.contains("Skill \"deploy\" not found.")),
        "{section:?}"
    );
}

#[test]
fn an_ambiguous_prompt_request_is_reported_without_selecting_a_source() {
    let skills = [skill("review", "/workspace/review"), skill("review", "/global/review")];
    let section = explicit_prompt_section(
        Catalog {
            skills: &skills,
            diagnostics: &[],
        },
        "$review this patch",
        &[],
        |_, _| panic!("an ambiguous request must not be loaded"),
    );

    assert!(section.text.contains("ambiguous"), "{section:?}");
    let notice = section.load_notice.expect("an ambiguous load has a status");
    assert!(notice.body.contains("Could not load review: ambiguous name"));
    assert!(!notice.body.contains("/workspace/review"));
    assert!(!notice.body.contains("/global/review"));
    let details = section.load_details.expect("ambiguity details are retained");
    assert!(details.contains("/workspace/review"), "{details}");
    assert!(details.contains("/global/review"), "{details}");
}

#[test]
fn a_partial_load_is_failed_because_complete_instructions_did_not_arrive() {
    let skills = [skill("review", "/workspace/review")];
    let section = explicit_prompt_section(
        Catalog {
            skills: &skills,
            diagnostics: &[],
        },
        "$review this patch",
        &[],
        |_, _| {
            SkillExecution::Loaded(SkillOutput {
                model_output: String::from("<skill_content name=\"review\" complete=\"false\">\nfirst chunk"),
                ..SkillOutput::default()
            })
        },
    );

    let notice = section.load_notice.as_ref().expect("a partial load has a status");
    assert!(notice.body.contains("0 loaded · 1 failed"), "{notice:?}");
    assert!(
        section
            .load_details
            .as_deref()
            .is_some_and(|details| details.contains("Complete instructions were not loaded.")),
        "{section:?}"
    );
}

#[test]
fn a_notice_from_every_load_is_kept_one_to_a_line() {
    let skills = [skill("deploy", "/a/deploy"), skill("review", "/a/review")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };
    let deploy = PathBuf::from("/a/deploy");
    let review = PathBuf::from("/a/review");
    let section = explicit_prompt_section(
        catalog,
        "",
        &[binding("deploy", &deploy), binding("review", &review)],
        |name, _| {
            SkillExecution::Loaded(SkillOutput {
                model_output: String::from("<skill_content name=\"test\" complete=\"true\">\nbody\n</skill_content>"),
                notice: Some(format!("[context] {name} truncated")),
                diagnostic_notice: None,
                loaded_file: None,
            })
        },
    );
    assert_eq!(
        section.notice.as_deref(),
        Some("[context] deploy truncated\n[context] review truncated\n")
    );
}

#[test]
fn a_notice_that_ended_its_own_line_does_not_get_a_second_one() {
    let skills = [skill("deploy", "/a/deploy")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };
    let section = explicit_prompt_section(catalog, "use the deploy skill", &[], |_, _| {
        SkillExecution::Loaded(SkillOutput {
            model_output: String::from("<skill_content name=\"deploy\" complete=\"true\">\nbody\n</skill_content>"),
            notice: Some(String::from("[context] deploy truncated\n")),
            diagnostic_notice: None,
            loaded_file: None,
        })
    });
    assert_eq!(section.notice.as_deref(), Some("[context] deploy truncated\n"));
}

#[test]
fn one_warning_about_one_catalog_is_said_once_however_many_skills_it_held() {
    let skills = [skill("deploy", "/a/deploy"), skill("review", "/a/review")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };
    let deploy = PathBuf::from("/a/deploy");
    let review = PathBuf::from("/a/review");
    let section = explicit_prompt_section(
        catalog,
        "",
        &[binding("deploy", &deploy), binding("review", &review)],
        |_, _| {
            SkillExecution::Loaded(SkillOutput {
                model_output: String::from("<skill_content name=\"test\" complete=\"true\">\nbody\n</skill_content>"),
                notice: None,
                diagnostic_notice: Some(String::from("skill discovery warning: one")),
                loaded_file: None,
            })
        },
    );
    assert_eq!(
        section.diagnostic_notice.as_deref(),
        Some("skill discovery warning: one\n")
    );
}
