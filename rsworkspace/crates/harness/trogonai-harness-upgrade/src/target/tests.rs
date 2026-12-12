use super::*;

const FULL_REVISION: &str = "0123456789abcdef0123456789abcdef01234567";

fn dev_manifest(version: &str, commit: &str) -> String {
    format!(r#"{{"version":"{version}","commit":"{commit}"}}"#)
}

fn stable_build(version: &str) -> CurrentBuild<'_> {
    CurrentBuild::new(Channel::Stable, version, "0123456789ab")
}

#[test]
fn a_manifest_names_a_build_that_can_be_asked_for_and_shown() {
    let target =
        Target::from_dev_manifest(dev_manifest("0.3.62", FULL_REVISION).as_bytes()).expect("a well-formed manifest");

    assert_eq!(target.channel(), Channel::Dev);
    assert_eq!(target.version().as_str(), "0.3.62");
    assert_eq!(target.artifact_ref(), "dev/0123456789abcdef0123456789abcdef01234567");
    assert_eq!(target.display_label(), "dev 0123456789ab");
}

#[test]
fn a_manifest_naming_something_that_is_not_a_commit_is_refused() {
    assert_eq!(
        Target::from_dev_manifest(dev_manifest("0.3.62", "../escape").as_bytes()),
        Err(ManifestError::Malformed)
    );
}

#[test]
fn a_manifest_naming_something_that_is_not_a_version_is_refused() {
    assert_eq!(
        Target::from_dev_manifest(dev_manifest("0.3", "0123456").as_bytes()),
        Err(ManifestError::Malformed)
    );
}

#[test]
fn a_manifest_larger_than_trogonai_reads_is_refused_rather_than_read() {
    let oversized = " ".repeat(MAX_MANIFEST_BYTES + 1);
    assert_eq!(
        Target::from_dev_manifest(oversized.as_bytes()),
        Err(ManifestError::TooLarge)
    );
}

#[test]
fn a_manifest_that_is_not_an_object_names_no_build() {
    for bytes in ["[]", "\"0.3.62\"", "null", "not json at all", ""] {
        assert_eq!(
            Target::from_dev_manifest(bytes.as_bytes()),
            Err(ManifestError::Malformed),
            "accepted {bytes:?}"
        );
    }
}

#[test]
fn a_manifest_missing_either_half_of_what_names_a_build_is_refused() {
    for bytes in [
        r#"{"commit":"0123456789abcdef"}"#,
        r#"{"version":"0.3.62"}"#,
        r#"{"version":"0.3.62","commit":62}"#,
        r#"{"version":null,"commit":"0123456789abcdef"}"#,
    ] {
        assert_eq!(
            Target::from_dev_manifest(bytes.as_bytes()),
            Err(ManifestError::Malformed),
            "accepted {bytes:?}"
        );
    }
}

#[test]
fn a_release_is_asked_for_by_the_agent_component_tag() {
    for raw in [" 0.0.1 \n", "0.0.1"] {
        let target = Target::stable(raw).expect("a version");
        assert_eq!(target.version().as_str(), "0.0.1");
        assert_eq!(target.artifact_ref(), "trogonai-agent@v0.0.1");
        assert_eq!(target.display_label(), "0.0.1");
        assert_eq!(target.revision(), None);
    }
}

#[test]
fn a_release_tag_names_a_release_only_when_it_is_the_agent_component_tag() {
    let target = Target::from_release_tag("trogonai-agent@v1.10.0").expect("an agent release tag");
    assert_eq!(target, Target::stable("1.10.0").expect("a version"));
    assert_eq!(target.artifact_ref(), "trogonai-agent@v1.10.0");
}

#[test]
fn a_tag_that_is_not_the_agent_component_tag_names_no_release() {
    for tag in [
        "v1.2.3",
        "1.2.3",
        "trogonai-agent@1.2.3",
        "trogonai-agent@vv1.2.3",
        "trogonai-agent@V1.2.3",
        "Trogonai-Agent@v1.2.3",
        "trogonai-agent@v1.2",
        "trogonai-agent@v1.2.3-rc.1",
        "trogonai-agent@v1.2.3/elsewhere",
        " trogonai-agent@v1.2.3",
        "trogonai-agent@v1.2.3\n",
        "acp-nats-stdio@v1.2.3",
        "trogonai-agent@v",
        "dev",
        "",
    ] {
        assert_eq!(
            Target::from_release_tag(tag),
            Err(InvalidVersionError),
            "accepted {tag:?}"
        );
    }
}

#[test]
fn a_release_older_than_the_one_running_is_not_installed_over_it() {
    let older = Target::stable("0.0.1").expect("a version");
    assert!(!older.should_install(&stable_build("0.0.2")));
    assert!(!older.should_install(&stable_build("0.4.5")));
}

#[test]
fn asking_for_the_other_channel_installs_whatever_the_versions_say() {
    let older = Target::stable("0.0.1").expect("a version");
    assert!(older.should_install(&CurrentBuild::new(Channel::Dev, "0.0.2", "abcdef012345")));
}

#[test]
fn a_release_is_newer_by_its_version_and_a_dev_build_by_its_commit() {
    let stable = Target::stable("0.3.63").expect("a version");
    assert!(stable.should_install(&stable_build("0.3.62")));

    let dev = Target::from_dev_manifest(dev_manifest("0.3.62", "abcdef0123456789abcdef0123456789abcdef01").as_bytes())
        .expect("a well-formed manifest");
    assert!(dev.should_install(&stable_build("0.3.62")));
    assert!(!dev.should_install(&CurrentBuild::new(Channel::Dev, "0.3.62", "abcdef012345")));
    assert!(dev.should_install(&CurrentBuild::new(Channel::Dev, "0.3.62", "0123456789ab")));
}

#[test]
fn a_dev_build_that_never_stamped_its_commit_is_always_out_of_date() {
    let dev =
        Target::from_dev_manifest(dev_manifest("0.3.62", FULL_REVISION).as_bytes()).expect("a well-formed manifest");
    assert!(dev.should_install(&CurrentBuild::new(Channel::Dev, "0.3.62", "unknown")));
}
