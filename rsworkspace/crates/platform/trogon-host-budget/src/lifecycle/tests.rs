use std::path::Path;

use super::scope_prefix;

#[test]
fn a_socket_names_its_scopes_the_same_in_every_build() {
    // A fixed value: an upgraded daemon must find the scopes the old binary named.
    assert_eq!(
        scope_prefix(Path::new("/tmp/host-budget-1000.sock")),
        "host-budget-4898fd190df04f8c-"
    );
}
