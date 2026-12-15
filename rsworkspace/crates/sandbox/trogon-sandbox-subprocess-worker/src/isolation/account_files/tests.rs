use std::path::Path;

use super::*;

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
