use super::CommandProfile;

#[test]
fn posix_profile_keeps_the_historical_utility_argv() {
    let profile = CommandProfile::posix();
    assert_eq!(profile.echo("hello"), ["echo", "hello"]);
    assert_eq!(profile.false_cmd(), ["false"]);
    assert_eq!(profile.pwd(), ["pwd"]);
    assert_eq!(profile.printenv("CONFORMANCE_VAR"), ["printenv", "CONFORMANCE_VAR"]);
    assert_eq!(profile.cat(), ["cat"]);
    assert_eq!(
        profile.cat_file("/tmp/conformance-a.txt"),
        ["cat", "/tmp/conformance-a.txt"]
    );
    assert_eq!(profile.sleep("30"), ["sleep", "30"]);
    assert_eq!(profile.sleep("300"), ["sleep", "300"]);
}

#[test]
fn uploaded_profile_dispatches_the_same_utilities_through_the_fixture() {
    let profile = CommandProfile::uploaded("/tmp/conformance-utils");
    assert_eq!(profile.echo("hello"), ["/tmp/conformance-utils", "echo", "hello"]);
    assert_eq!(profile.false_cmd(), ["/tmp/conformance-utils", "false"]);
    assert_eq!(profile.pwd(), ["/tmp/conformance-utils", "pwd"]);
    assert_eq!(
        profile.printenv("CONFORMANCE_VAR"),
        ["/tmp/conformance-utils", "printenv", "CONFORMANCE_VAR"]
    );
    assert_eq!(profile.cat(), ["/tmp/conformance-utils", "cat"]);
    assert_eq!(
        profile.cat_file("/tmp/conformance-a.txt"),
        ["/tmp/conformance-utils", "cat", "/tmp/conformance-a.txt"]
    );
    assert_eq!(profile.sleep("30"), ["/tmp/conformance-utils", "sleep", "30"]);
    assert_eq!(profile.sleep("300"), ["/tmp/conformance-utils", "sleep", "300"]);
}
