use super::*;
use crate::builtin_specs::SLASH_REGISTRY;
use crate::fixture::slash_registry;

#[derive(Default)]
struct Recorder {
    calls: Vec<String>,
}

impl CommandHandlers for Recorder {
    type Error = ();

    fn quit(&mut self) -> Result<(), Self::Error> {
        self.calls.push("quit".to_owned());
        Ok(())
    }

    fn clear_screen(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn new_session(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn reset_session(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn resume_session(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn rename_session(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn fork_session(&mut self) -> Result<(), Self::Error> {
        self.calls.push("fork".to_owned());
        Ok(())
    }

    fn show_help(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn login(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn logout(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn setup(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn show_status(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn attach_image(&mut self, path: &str) -> Result<(), Self::Error> {
        self.calls.push(format!("image {path}"));
        Ok(())
    }

    fn manage_images(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn handle_queue(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.calls.push(format!("queue {rest}"));
        Ok(())
    }

    fn handle_model(&mut self, query: &str) -> Result<(), Self::Error> {
        self.calls.push(format!("model {query}"));
        Ok(())
    }

    fn handle_effort(&mut self, level: &str) -> Result<(), Self::Error> {
        self.calls.push(format!("effort {level}"));
        Ok(())
    }

    fn show_models(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn handle_permissions(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn handle_allowlist(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn show_stats(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn show_usage(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn undo_last(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn handle_mcp(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn handle_skills(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn copy_last(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn submit_feedback(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn create_trace(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn compact_history(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn handle_settings(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn handle_alias(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn show_credits(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn paste_clipboard(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn toggle_fast(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn handle_appearance(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn handle_sandbox(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn handle_statusline(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn handle_notifications(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.calls.push(format!("sound {rest}"));
        Ok(())
    }

    fn handle_shell(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.calls.push(format!("shell {rest}"));
        Ok(())
    }

    fn handle_workspace(&mut self, _rest: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn show_version(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn unknown(&mut self, command: &str) -> Result<(), Self::Error> {
        self.calls.push(format!("unknown {command}"));
        Ok(())
    }
}

#[test]
fn every_listed_slash_command_routes_to_a_named_handler() {
    for spec in crate::SLASH_SPECS {
        if spec.catalog.is_none() {
            continue;
        }
        let mut recorder = Recorder::default();
        route(crate::SLASH_REGISTRY, &mut recorder, spec.command).expect("a listed command is routable");
        assert!(
            recorder.calls.iter().all(|call| !call.starts_with("unknown ")),
            "{} is advertised but routed as unknown",
            spec.command
        );
    }
}

#[test]
fn effort_is_listed_in_help_and_routes_a_typed_payload() {
    assert_eq!(
        parse(SLASH_REGISTRY, "/effort\t future-tier "),
        ParsedCommand::Effort("future-tier")
    );
    let mut recorder = Recorder::default();
    route(SLASH_REGISTRY, &mut recorder, "/effort future-tier").unwrap();
    assert_eq!(recorder.calls, ["effort future-tier"]);
    assert!(crate::help::render_slash_help(SLASH_REGISTRY).contains("/effort [level]"));
}

#[test]
fn parse_extracts_a_payload_and_trims_around_it() {
    assert_eq!(
        parse(slash_registry(), "/model claude-opus"),
        ParsedCommand::Model("claude-opus")
    );
    assert_eq!(
        parse(slash_registry(), "/model \t claude-opus \t "),
        ParsedCommand::Model("claude-opus")
    );
    assert_eq!(parse(slash_registry(), "/sound"), ParsedCommand::Notifications(""));
    assert_eq!(
        parse(slash_registry(), "/allowlist add command \"git *\""),
        ParsedCommand::Allowlist("add command \"git *\"")
    );
}

#[test]
fn parse_reaches_a_command_through_its_alias() {
    assert_eq!(
        parse(slash_registry(), "/img screenshot.png"),
        ParsedCommand::Image("screenshot.png")
    );
    assert_eq!(parse(slash_registry(), "/exit"), ParsedCommand::Quit);
}

#[test]
fn parse_answers_unknown_for_anything_else() {
    assert_eq!(parse(slash_registry(), "/pr ready for review"), ParsedCommand::Unknown);
    assert_eq!(parse(slash_registry(), "/models extra"), ParsedCommand::Unknown);
    assert_eq!(parse(slash_registry(), "/background"), ParsedCommand::Unknown);
    assert_eq!(parse(slash_registry(), ""), ParsedCommand::Unknown);
}

#[test]
fn route_calls_the_handler_the_line_names() {
    let mut recorder = Recorder::default();
    for command in ["/quit", "/model claude-opus", "/image shot.png", "/sound off", "/nope"] {
        route(slash_registry(), &mut recorder, command).expect("the recorder never fails");
    }
    assert_eq!(
        recorder.calls,
        vec![
            "quit",
            "model claude-opus",
            "image shot.png",
            "sound off",
            "unknown /nope",
        ]
    );
}
