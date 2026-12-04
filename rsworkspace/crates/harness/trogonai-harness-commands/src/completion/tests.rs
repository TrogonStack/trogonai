use super::*;
use crate::builtin_specs::SLASH_REGISTRY;
use crate::fixture::slash_registry;

fn nth(prefix: &str, index: usize) -> Option<&'static str> {
    nth_slash_completion(slash_registry(), prefix, index)
}

fn label(prefix: &str, index: usize) -> Option<&'static str> {
    nth_slash_completion_label(slash_registry(), prefix, index)
}

fn count(prefix: &str) -> usize {
    slash_completion_count(slash_registry(), prefix)
}

fn has_args(command: &str) -> bool {
    slash_completion_has_args(slash_registry(), command)
}

#[test]
fn completion_matches_prefix_and_aliases() {
    let registry = slash_registry();
    assert_eq!(first_slash_completion(registry, "/he"), Some("/help"));
    assert_eq!(first_slash_completion(registry, "/i"), Some("/images"));
    assert_eq!(first_slash_completion(registry, "/imag"), Some("/images"));
    assert_eq!(first_slash_completion(registry, "/img"), None);
    assert_eq!(first_slash_completion(registry, "/help"), None);
    assert_eq!(first_slash_completion(registry, "hello"), None);
    assert_eq!(first_slash_completion(registry, ""), None);
}

#[test]
fn aliases_take_their_command_s_place_in_registry_order() {
    assert_eq!(count("/im"), 2);
    assert_eq!(nth("/im", 0), Some("/images"));
    assert_eq!(nth("/im", 1), Some("/image"));
    assert_eq!(nth("/img", 0), Some("/img"));
    assert_eq!(nth("/im", 2), None);
}

#[test]
fn substring_matches_rank_after_prefix_matches() {
    assert_eq!(nth_slash_completion(SLASH_REGISTRY, "/name", 0), Some("/rename"));
    assert_eq!(
        nth_slash_completion_category(SLASH_REGISTRY, "/name", 0),
        Some(SlashPresentationCategory::Session)
    );
}

#[test]
fn completion_skips_a_command_the_catalogue_does_not_list() {
    assert_eq!(count("/skills"), 0);
    assert_eq!(nth("/skills", 0), None);
}

#[test]
fn completion_carries_the_label_the_description_and_the_category() {
    let registry = slash_registry();
    assert_eq!(label("/he", 0), Some("/help"));
    assert_eq!(
        nth_slash_completion_description(registry, "/he", 0),
        Some("Show what the commands are")
    );
    assert_eq!(
        nth_slash_completion_category(registry, "/he", 0),
        Some(crate::spec::SlashPresentationCategory::General)
    );
    assert_eq!(nth_slash_completion_category(registry, "/permissions ", 0), None);
    assert_eq!(nth_slash_completion_description(registry, "/he", 1), None);
}

#[test]
fn completion_prefix_normalizes_leading_whitespace_and_keeps_argument_queries() {
    let registry = slash_registry();
    assert_eq!(slash_completion_prefix(registry, "\n   /he"), Some("/he"));
    assert_eq!(slash_completion_prefix(registry, "/sandbox "), Some("/sandbox "));
    assert_eq!(slash_completion_prefix(registry, "/sandbox\nos"), Some("/sandbox\nos"));
    assert_eq!(
        slash_completion_prefix(registry, "/not-a-command "),
        Some("/not-a-command ")
    );
}

#[test]
fn completion_prefix_yields_to_a_submitted_no_argument_command() {
    let registry = slash_registry();
    assert_eq!(slash_completion_prefix(registry, "/models"), Some("/models"));
    assert_eq!(slash_completion_prefix(registry, "/models "), None);
    assert_eq!(slash_completion_prefix(registry, "\n\t/models\nignored"), None);
    assert_eq!(slash_completion_prefix(registry, "/exit\t"), None);
}

#[test]
fn sandbox_completions_are_the_public_modes_only() {
    assert_eq!(count("/sandbox "), 2);
    assert_eq!(nth("/sandbox ", 0), Some("/sandbox os"));
    assert_eq!(nth("/sandbox ", 1), Some("/sandbox none"));
    assert_eq!(label("/sandbox ", 0), Some("os"));
    assert_eq!(count("/sandbox o"), 2);
    assert_eq!(nth("/sandbox o", 1), Some("/sandbox none"));
    assert_eq!(nth("/sandbox o", 0), Some("/sandbox os"));
    assert_eq!(count("/sandbox m"), 0);
}

#[test]
fn sound_completions_are_the_three_controls() {
    assert_eq!(count("/sound "), 3);
    assert_eq!(nth("/sound ", 0), Some("/sound on"));
    assert_eq!(nth("/sound ", 1), Some("/sound off"));
    assert_eq!(nth("/sound ", 2), Some("/sound max"));
    assert_eq!(label("/sound of", 0), Some("off"));
    assert_eq!(label("/sound ma", 0), Some("max"));
    assert_eq!(arg_completion_anchor("/sound "), Some("/sound ".len()));
}

#[test]
fn permission_completions_are_the_modes_then_the_rule_management() {
    assert_eq!(count("/permissions "), 6);
    let all: Vec<&str> = (0..6).filter_map(|index| label("/permissions ", index)).collect();
    assert_eq!(all, vec!["ask", "auto", "remember", "revoke", "yolo", "reset"]);
    assert_eq!(count("/permissions a"), 2);
    assert_eq!(count("/permissions as"), 1);
    assert_eq!(count("/permissions r"), 3);
    assert_eq!(nth("/permissions r", 2), Some("/permissions reset"));
    assert_eq!(count("/permissions x"), 0);
}

#[test]
fn grouped_and_flat_appearance_completions_carry_their_whole_label() {
    assert_eq!(count("/input "), 2);
    assert_eq!(label("/input ", 0), Some("lines"));
    assert_eq!(label("/input t", 0), Some("tint"));
    assert_eq!(arg_completion_index_for_label("/input ", "tint"), Some(1));
    assert_eq!(arg_completion_index_for_label("/input ", "nope"), None);

    assert_eq!(count("/appearance "), 4);
    assert_eq!(nth("/appearance ", 0), Some("/appearance input lines"));
    assert_eq!(label("/appearance presentation m", 0), Some("presentation minimal"));
    assert_eq!(arg_completion_anchor("/appearance "), Some("/appearance ".len()));

    assert_eq!(count("/maxxing "), 2);
    assert_eq!(label("/maxxing m", 0), Some("minimal"));
    assert_eq!(arg_completion_index_for_label("/maxxing ", "legacy"), Some(1));
}

#[test]
fn workspace_completions_keep_the_path_actions_open() {
    assert_eq!(count("/workspace "), 4);
    assert_eq!(nth("/workspace ", 0), Some("/workspace list"));
    assert_eq!(nth("/workspace a", 0), Some("/workspace add"));
    assert_eq!(label("/workspace a", 0), Some("add"));
    assert!(has_args("/workspace add"));
    assert!(has_args("/workspace remove"));
    assert!(!has_args("/workspace clear"));
}

#[test]
fn allowlist_completions_stage_scope_then_action_then_kind() {
    assert_eq!(count("/allowlist "), 6);
    let staged: Vec<&str> = (0..6).filter_map(|index| label("/allowlist ", index)).collect();
    assert_eq!(staged, vec!["view", "add", "remove", "reset", "local", "user"]);
    assert_eq!(count("/allowlist re"), 2);
    assert_eq!(nth("/allowlist re", 0), Some("/allowlist remove"));
    assert_eq!(nth("/allowlist re", 1), Some("/allowlist reset"));
    assert_eq!(count("/allowlist nope "), 0);

    assert_eq!(count("/allowlist add "), 4);
    assert_eq!(nth("/allowlist add ", 3), Some("/allowlist add web-fetch-domain"));
    assert_eq!(label("/allowlist add web-", 0), Some("web-fetch-domain"));
    assert_eq!(count("/allowlist add u"), 1);

    assert_eq!(count("/allowlist add tool "), 13);
    assert_eq!(nth("/allowlist add tool ", 0), Some("/allowlist add tool read_file"));
    assert_eq!(count("/allowlist add tool write"), 1);
    assert_eq!(label("/allowlist add tool write", 0), Some("write_file"));

    assert_eq!(count("/allowlist reset "), 5);
    assert_eq!(nth("/allowlist reset ", 4), Some("/allowlist reset all"));
    assert_eq!(label("/allowlist reset c", 0), Some("commands"));

    assert_eq!(count("/allowlist view "), 3);
    assert_eq!(nth("/allowlist view ", 0), Some("/allowlist view effective"));
}

#[test]
fn a_scope_stages_the_same_actions_again() {
    assert_eq!(count("/allowlist user "), 3);
    assert_eq!(nth("/allowlist user ", 0), Some("/allowlist user add"));
    assert_eq!(nth("/allowlist user ", 2), Some("/allowlist user reset"));
    assert_eq!(count("/allowlist user add "), 4);
    assert_eq!(nth("/allowlist user add ", 0), Some("/allowlist user add command"));
    assert_eq!(count("/allowlist user add tool "), 13);
    assert_eq!(
        nth("/allowlist user add tool ", 0),
        Some("/allowlist user add tool read_file")
    );
    assert_eq!(count("/allowlist local reset "), 5);
    assert_eq!(nth("/allowlist local reset ", 4), Some("/allowlist local reset all"));
}

#[test]
fn a_staged_allowlist_completion_says_whether_more_is_expected() {
    assert!(has_args("/allowlist add"));
    assert!(has_args("/allowlist remove"));
    assert!(has_args("/allowlist reset"));
    assert!(has_args("/allowlist add command"));
    assert!(has_args("/allowlist remove url"));
    assert!(has_args("/allowlist add web-fetch-domain"));
    assert!(has_args("/allowlist user"));
    assert!(has_args("/allowlist user add"));
    assert!(has_args("/allowlist local remove tool"));
    assert!(has_args("/allowlist view"));
    assert!(!has_args("/allowlist view user"));
    assert!(!has_args("/allowlist reset all"));
    assert!(!has_args("/allowlist reset web-fetch-domains"));
}

#[test]
fn an_anchor_is_absent_when_the_line_is_not_completing_arguments() {
    assert_eq!(arg_completion_anchor("/he"), None);
    assert_eq!(arg_completion_anchor("/allowlist "), Some("/allowlist ".len()));
    assert_eq!(
        arg_completion_anchor("/allowlist add tool wr"),
        Some("/allowlist add tool ".len())
    );
    assert_eq!(arg_completion_anchor(""), None);
}

#[test]
fn an_argument_query_trims_the_blanks_around_it() {
    assert_eq!(
        arg_completion_query("/sandbox \t os \t ", ArgCompletionCommand::Sandbox),
        Some("os")
    );
    assert_eq!(arg_completion_query("/sandbox", ArgCompletionCommand::Sandbox), None);
    assert_eq!(
        arg_completion_query("/statusline x", ArgCompletionCommand::Sandbox),
        None
    );
    assert_eq!(allowlist_arg_completion_query("/allowlist  add "), Some("add "));
    assert_eq!(allowlist_arg_completion_query("/help"), None);
}
