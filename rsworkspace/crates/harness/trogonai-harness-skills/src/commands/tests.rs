use std::path::PathBuf;

use futures_executor::block_on;

use super::*;
use crate::contract::SkillSource;
use crate::skill::SkillName;

fn skill(name: &str, path: &str, source: SkillSource) -> Skill {
    Skill::new(
        SkillName::new(name).expect("the fixture names are ordinary"),
        String::new(),
        PathBuf::from(path),
        source,
    )
}

fn request(skills: &[Skill]) -> CommandRequest<'_> {
    CommandRequest::new(Path::new("/home/.trogonai-agent/skills"), skills)
}

#[test]
fn a_name_nothing_holds_resolves_to_nothing() {
    let skills = [skill("other", "/w/skills/other", SkillSource::WorkspaceShared)];

    assert!(request(&skills).find("review").is_none());
}

#[test]
fn the_skill_this_side_installed_wins_over_one_it_only_found() {
    let skills = [
        skill("review", "/w/.claude/skills/review", SkillSource::WorkspaceClaude),
        skill(
            "review",
            "/home/.trogonai-agent/skills/review",
            SkillSource::GlobalTrogonai,
        ),
    ];

    let found = request(&skills).find("review").expect("a skill answers");

    assert_eq!(found.path(), Path::new("/home/.trogonai-agent/skills/review"));
    assert!(
        found.is_managed_install(),
        "remove can only act on the managed root, so that is the one a command means"
    );
}

#[test]
fn a_name_only_a_compatibility_root_holds_still_resolves_to_it() {
    let skills = [
        skill("review", "/w/.claude/skills/review", SkillSource::WorkspaceClaude),
        skill("review", "/w/.codex/skills/review", SkillSource::WorkspaceCodex),
    ];

    let found = request(&skills).find("review").expect("a skill answers");

    assert_eq!(
        found.path(),
        Path::new("/w/.claude/skills/review"),
        "with nothing managed to prefer, discovery order decides"
    );
    assert!(!found.is_managed_install());
}

#[test]
fn an_empty_line_means_the_menu() {
    assert_eq!(Command::parse(""), Command::List);
    assert_eq!(Command::parse("  \t "), Command::List);
    assert_eq!(Command::parse("list"), Command::List);
}

#[test]
fn every_word_the_command_answers_to_is_read_as_itself() {
    assert_eq!(Command::parse("show  review "), Command::Show("review"));
    assert_eq!(Command::parse("create review"), Command::Create("review"));
    assert_eq!(Command::parse("remove review"), Command::Remove("review"));
    assert_eq!(Command::parse("path"), Command::Path);
}

#[test]
fn a_word_the_command_does_not_answer_to_asks_what_it_does() {
    for line in ["wat", "show", "remove", "paths", "list extra"] {
        assert_eq!(Command::parse(line), Command::Usage, "{line} is not a command");
    }
}

#[test]
fn installing_reads_the_same_whichever_word_asked_for_it() {
    let expected = Command::Install(InstallCommand {
        source: "owner/repo",
        filter: None,
    });

    assert_eq!(Command::parse("add owner/repo"), expected);
    assert_eq!(Command::parse("install  owner/repo  "), expected);
}

#[test]
fn a_skill_named_on_the_line_is_read_apart_from_the_source() {
    let expected = Command::Install(InstallCommand {
        source: "owner/repo",
        filter: Some("review"),
    });

    assert_eq!(Command::parse("add owner/repo --skill review"), expected);
    assert_eq!(Command::parse("add owner/repo --skill=review"), expected);
}

#[test]
fn a_line_that_reports_a_change_asks_for_the_list_to_be_read_again() {
    assert_eq!(
        Notice::changing("Removed skill 'review'."),
        Notice {
            text: "Removed skill 'review'.".to_owned(),
            reload: true,
        }
    );
    assert!(!Notice::reporting("Skill 'review' not found.").reload);
}

#[test]
fn an_install_that_wrote_nothing_is_told_apart_from_one_that_wrote_something() {
    assert!(InstallResult::empty().is_empty());
    assert!(
        !InstallResult {
            installed: vec!["review".to_owned()],
        }
        .is_empty()
    );
}

#[test]
fn a_provider_answers_the_commands_it_is_handed() {
    struct Listing;

    #[async_trait]
    impl Provider for Listing {
        fn parse<'input>(&self, rest: &'input str) -> Command<'input> {
            if rest.is_empty() {
                Command::List
            } else {
                Command::Show(rest)
            }
        }

        async fn execute(
            &self,
            command: Command<'_>,
            request: CommandRequest<'_>,
        ) -> Result<CommandResult, ProviderError> {
            match command {
                Command::List => Ok(CommandResult::OpenMenu),
                Command::Show(name) => match request.find(name) {
                    Some(found) => Ok(CommandResult::FocusMenu(found.name().to_string())),
                    None => Err(ProviderError::new(format!("Skill '{name}' not found."))),
                },
                _ => Err(ProviderError::new("not offered")),
            }
        }
    }

    let skills = [skill(
        "review",
        "/home/.trogonai-agent/skills/review",
        SkillSource::GlobalTrogonai,
    )];
    let request = request(&skills);

    assert_eq!(Listing.parse(""), Command::List);
    block_on(async {
        assert_eq!(
            Listing.execute(Listing.parse(""), request).await,
            Ok(CommandResult::OpenMenu)
        );
        assert_eq!(
            Listing.execute(Listing.parse("review"), request).await,
            Ok(CommandResult::FocusMenu("review".to_owned()))
        );
        assert_eq!(
            Listing.execute(Listing.parse("absent"), request).await,
            Err(ProviderError::new("Skill 'absent' not found."))
        );
    });
}
