use super::GitRepositoryUrl;

#[test]
fn accepts_only_an_exact_https_repository_url() {
    let exact = "https://git.example.test:8443/team/nested/project.git";
    let repository = GitRepositoryUrl::try_from(exact.to_string());
    assert!(repository.is_ok_and(|repository| repository.as_str() == exact));
    for ambiguous in [
        "http://git.example.test/team/project.git",
        "https://user:synthetic@git.example.test/team/project.git",
        "https://git.example.test/team/project.git/",
        "https://git.example.test/team/project.git?query",
        "https://git.example.test/team/project.git#ref",
        "https://git.example.test/team/%2Fproject.git",
        "https://git.example.test/team/../other/project.git",
        "https://git.example.test/",
        "https://GIT.example.test/team/project.git",
    ] {
        assert!(GitRepositoryUrl::try_from(ambiguous.to_string()).is_err());
    }
}
