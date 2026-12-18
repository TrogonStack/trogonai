use std::path::Path;

use trogon_sandbox_contract::{DirectoryMarker, FsPathEntry};

use super::*;

fn denying_reads(paths: &[&str]) -> FsPolicy {
    let entries = paths
        .iter()
        .map(|path| FsPathEntry::Literal {
            path: LiteralPath::new(*path).expect("a literal path"),
            directory: DirectoryMarker::default(),
        })
        .collect();
    FsPolicy::new(entries, vec![], vec![], vec![], vec![], vec![]).expect("a valid policy")
}

fn mounted(accounts: &AccountFiles) -> Vec<String> {
    accounts.mount_args().chunks(3).map(|mount| mount[2].clone()).collect()
}

#[test]
fn passwd_record_names_the_sandbox_identity_and_its_shell() {
    assert_eq!(
        passwd_record(1000, 1000, Path::new("/workspace"), "/bin/bash"),
        "sandbox:x:1000:1000::/workspace:/bin/bash\n"
    );
}

#[test]
fn root_keeps_its_usual_name() {
    assert_eq!(
        passwd_record(0, 0, Path::new("/workspace"), "/bin/sh"),
        "root:x:0:0::/workspace:/bin/sh\n"
    );
    assert_eq!(group_record(0, 0), "root:x:0:\n");
}

#[test]
fn a_home_that_would_break_the_record_is_replaced() {
    for home in ["/work:space", "/work\nevil:x:0:0::/:/bin/sh", "relative"] {
        assert_eq!(
            passwd_record(1000, 100, Path::new(home), "/bin/sh"),
            "sandbox:x:1000:100::/:/bin/sh\n",
            "{home:?}"
        );
    }
}

#[test]
fn group_record_names_the_primary_group() {
    assert_eq!(group_record(1000, 100), "sandbox:x:100:\n");
}

#[test]
fn both_records_are_mounted_without_a_policy_or_a_deny() {
    for policy in [None, Some(denying_reads(&["/var/secret"]))] {
        let mut accounts = AccountFiles::open(1000, 100, Path::new("/workspace")).expect("records");
        if let Some(policy) = &policy {
            accounts = accounts.readable_under(policy);
        }
        assert_eq!(mounted(&accounts), ["/etc/passwd", "/etc/group"]);
        assert_eq!(accounts.inherited_fds().len(), 2);
    }
}

#[test]
fn a_denied_record_is_not_mounted() {
    let policy = denying_reads(&["/etc/passwd"]);
    let accounts = AccountFiles::open(1000, 100, Path::new("/workspace"))
        .expect("records")
        .readable_under(&policy);
    assert_eq!(mounted(&accounts), ["/etc/group"]);
    assert_eq!(accounts.inherited_fds().len(), 1);
}

#[test]
fn a_denied_etc_hides_both_records() {
    let policy = denying_reads(&["/etc"]);
    let accounts = AccountFiles::open(1000, 100, Path::new("/workspace"))
        .expect("records")
        .readable_under(&policy);
    assert!(accounts.mount_args().is_empty());
    assert!(accounts.inherited_fds().is_empty());
}
