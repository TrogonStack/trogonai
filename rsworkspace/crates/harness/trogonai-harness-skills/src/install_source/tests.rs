use super::*;

fn parse(source: &str) -> InstallSource<'_> {
    InstallSource::parse(source, None).expect("the fixture sources are readable")
}

#[test]
fn a_bare_repository_is_taken_as_it_stands() {
    let parsed = parse("owner/repo");

    assert_eq!(parsed.source, "owner/repo");
    assert_eq!(parsed.filter, None);
    assert_eq!(parsed.clone_url(), "https://github.com/owner/repo.git");
    assert_eq!(parsed.repo_name(), "repo");
}

#[test]
fn surrounding_whitespace_is_not_part_of_the_source() {
    assert_eq!(parse("  owner/repo \n").source, "owner/repo");
}

#[test]
fn naming_nothing_to_install_from_is_refused() {
    assert_eq!(
        InstallSource::parse("   \t\r\n", None),
        Err(InstallSourceError::NoSource)
    );
}

#[test]
fn a_repository_can_name_one_skill_after_an_at_sign() {
    let parsed = parse("owner/repo@review");

    assert_eq!(parsed.source, "owner/repo");
    assert_eq!(parsed.filter, Some("review"));
}

#[test]
fn an_at_sign_inside_a_url_or_a_path_does_not_name_a_skill() {
    for source in [
        "https://example.test/owner/repo@v1",
        "git@github.com:owner/repo.git",
        "/abs/olute/path@v1",
        "./relative/path@v1",
        "../relative/path@v1",
        "~/home/path@v1",
        "repo@v1",
    ] {
        assert_eq!(parse(source).filter, None, "{source} names no skill");
    }
}

#[test]
fn a_trailing_at_sign_names_no_skill() {
    assert_eq!(parse("owner/repo@").filter, None);
}

#[test]
fn a_skills_dot_sh_link_names_its_repository_and_skill() {
    let parsed = parse("https://skills.sh/owner/repo/review");

    assert_eq!(parsed.source, "owner/repo");
    assert_eq!(parsed.filter, Some("review"));
    assert_eq!(parsed.clone_url(), "https://github.com/owner/repo.git");
}

#[test]
fn a_skills_dot_sh_link_without_a_skill_installs_the_whole_repository() {
    let parsed = parse("skills.sh/owner/repo");

    assert_eq!(parsed.source, "owner/repo");
    assert_eq!(parsed.filter, None);
}

#[test]
fn an_empty_segment_in_a_link_does_not_cut_the_repository_short() {
    let parsed = parse("https://skills.sh//owner//repo/review");

    assert_eq!(
        parsed.source, "owner//repo",
        "the span runs from the owner to the end of the repository"
    );
    assert_eq!(parsed.filter, Some("review"));
}

#[test]
fn a_pasted_npx_line_installs_what_the_line_meant() {
    let parsed = parse("npx -y skills add owner/repo --skill review");

    assert_eq!(parsed.source, "owner/repo");
    assert_eq!(parsed.filter, Some("review"));
}

#[test]
fn a_pasted_bunx_line_reads_the_same_way() {
    let parsed = parse("bunx skills add -g owner/repo --skill=review");

    assert_eq!(parsed.source, "owner/repo");
    assert_eq!(parsed.filter, Some("review"));
}

#[test]
fn a_flag_the_wrapper_understands_is_never_mistaken_for_a_source() {
    let parsed = parse("npx --yes skills add --verbose owner/repo");

    assert_eq!(parsed.source, "owner/repo");
    assert_eq!(parsed.filter, None);
}

#[test]
fn a_line_that_names_no_source_is_read_as_a_source_of_its_own() {
    let parsed = parse("npx skills add --skill review");

    assert_eq!(
        parsed.source, "npx skills add --skill review",
        "with nothing left over there is no command to have pasted"
    );
}

#[test]
fn a_line_that_only_mentions_skills_add_is_not_a_pasted_command() {
    assert!(!looks_like_install_command("owner/skills add"));
    assert!(!looks_like_install_command("npx other add owner/repo"));
    assert!(looks_like_install_command("  npx skills add owner/repo  "));
    assert!(looks_like_install_command("bunx skills add owner/repo"));
}

#[test]
fn two_places_naming_the_same_skill_agree() {
    let parsed = InstallSource::parse("owner/repo@review", Some("review")).expect("both name the same skill");

    assert_eq!(parsed.source, "owner/repo");
    assert_eq!(parsed.filter, Some("review"));
}

#[test]
fn two_places_naming_different_skills_install_neither() {
    assert_eq!(
        InstallSource::parse("owner/repo@review", Some("other")),
        Err(InstallSourceError::ConflictingFilter)
    );
}

#[test]
fn a_place_that_named_no_skill_does_not_disagree_with_one_that_did() {
    let parsed = InstallSource::parse("owner/repo", Some("review")).expect("only one place named a skill");

    assert_eq!(parsed.filter, Some("review"));
    assert_eq!(
        InstallSource::parse("owner/repo@review", Some(""))
            .expect("an empty name is no name")
            .filter,
        Some("review")
    );
}

#[test]
fn a_url_is_cloned_as_written() {
    for source in ["https://example.test/owner/repo.git", "git@github.com:owner/repo.git"] {
        let parsed = parse(source);
        assert_eq!(parsed.clone_url(), source);
    }
}

#[test]
fn a_directory_name_comes_from_the_last_part_of_the_source() {
    assert_eq!(parse("https://example.test/owner/repo.git").repo_name(), "repo");
    assert_eq!(parse("git@github.com:owner/repo.git").repo_name(), "repo");
    assert_eq!(parse("owner/repo").repo_name(), "repo");
    assert_eq!(parse("repo").repo_name(), "repo");
    assert_eq!(parse("repo.git").repo_name(), "repo");
}
