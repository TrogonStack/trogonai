use super::*;

#[test]
fn an_identity_written_before_birth_existed_reads_back_unreported() {
    let legacy = r#"{"device":7,"inode":42,"kind":"file"}"#;
    let identity: FileIdentity = serde_json::from_str(legacy).expect("legacy identity");

    assert_eq!(identity.birth, FileBirth::Unreported);
    assert_eq!(
        serde_json::to_string(&identity).expect("serializes"),
        legacy,
        "an unreported birth adds nothing to the written form"
    );
}

#[test]
fn a_reported_birth_is_written_and_read_back() {
    let identity = FileIdentity {
        device: 7,
        inode: 42,
        kind: FileKind::File,
        birth: FileBirth::At {
            seconds: 1_795_400_000,
            nanoseconds: 414_846_304,
        },
    };
    let written = serde_json::to_string(&identity).expect("serializes");

    assert_eq!(
        serde_json::from_str::<FileIdentity>(&written).expect("reads back"),
        identity
    );
}
