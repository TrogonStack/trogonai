use super::*;

#[test]
fn a_later_binding_replaces_an_earlier_one_for_the_same_name() {
    let environment = MapEnvironment::new()
        .with("TROGONAI_AGENT_TRACE", "0")
        .with("TROGONAI_AGENT_TRACE", "1");
    assert_eq!(environment.var("TROGONAI_AGENT_TRACE").as_deref(), Some("1"));
}

#[test]
fn an_unbound_name_reads_as_unbound_and_not_as_empty() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_TRACE", "1");
    assert_eq!(environment.var("TROGONAI_AGENT_TRACE_LOG"), None);
    assert_eq!(NoEnvironment.var("TROGONAI_AGENT_TRACE"), None);
}

#[test]
fn a_snapshot_owns_an_independent_copy_of_every_binding() {
    let environment = MapEnvironment::new()
        .with("PATH", "/original/bin")
        .with("HOME", "/home/trogonai");
    let mut snapshot = environment.snapshot().expect("the map is available");
    snapshot.insert("PATH".to_owned(), "/changed/bin".to_owned());

    assert_eq!(environment.var("PATH").as_deref(), Some("/original/bin"));
    assert_eq!(snapshot.get("HOME").map(String::as_str), Some("/home/trogonai"));
}

#[test]
fn unavailable_and_available_but_empty_environments_are_distinct() {
    assert_eq!(NoEnvironment.snapshot(), None);
    assert_eq!(MapEnvironment::new().snapshot(), Some(BTreeMap::new()));
}

#[test]
fn the_windows_variables_answer_when_the_unix_ones_do_not() {
    let environment = MapEnvironment::new()
        .with("COMSPEC", "C:\\Windows\\system32\\cmd.exe")
        .with("USERPROFILE", "C:\\Users\\dev");
    assert_eq!(
        shell_path(&environment).as_deref(),
        Some("C:\\Windows\\system32\\cmd.exe")
    );
    assert_eq!(home_directory(&environment).as_deref(), Some("C:\\Users\\dev"));
}

#[test]
fn the_unix_variables_win_when_both_are_set() {
    let environment = MapEnvironment::new()
        .with("SHELL", "/bin/zsh")
        .with("COMSPEC", "cmd.exe")
        .with("HOME", "/home/dev")
        .with("USERPROFILE", "C:\\Users\\dev");
    assert_eq!(shell_path(&environment).as_deref(), Some("/bin/zsh"));
    assert_eq!(home_directory(&environment).as_deref(), Some("/home/dev"));
}

#[test]
fn only_an_absolute_home_is_a_profile_home() {
    assert_eq!(profile_home(&NoEnvironment), None);
    for value in ["", "relative/home", "./home", "~"] {
        let environment = MapEnvironment::new().with("HOME", value);
        assert_eq!(profile_home(&environment), None, "HOME={value:?} reads as unset");
        assert_eq!(
            environment.var("HOME").as_deref(),
            Some(value),
            "the raw value is still there for whatever passes it on"
        );
    }

    let environment = MapEnvironment::new().with("HOME", "/Users/example");
    let home = profile_home(&environment).expect("an absolute HOME");
    assert_eq!(home.as_str(), "/Users/example");
    assert_eq!(home.as_path(), Path::new("/Users/example"));
}

#[test]
fn a_relative_home_gives_way_to_the_windows_variable_as_an_unset_one_does() {
    let unset = MapEnvironment::new().with("USERPROFILE", "C:\\Users\\dev");
    let relative = unset.clone().with("HOME", "relative/home");

    assert_eq!(home_directory(&relative), home_directory(&unset));
    assert_eq!(
        home_directory(&MapEnvironment::new().with("HOME", "relative/home")),
        None
    );
}

#[test]
fn an_environment_that_names_neither_shell_nor_home_reads_as_unbound() {
    assert_eq!(shell_path(&MapEnvironment::new()), None);
    assert_eq!(home_directory(&NoEnvironment), None);
}
