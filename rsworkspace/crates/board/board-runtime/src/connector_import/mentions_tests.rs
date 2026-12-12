use std::collections::{BTreeMap, BTreeSet};

use board_domain::board::{AccessContext, Permission, Principal};
use board_domain::thread::{ActorProfile, ConnectorActor, ConnectorActorKind};

use super::rewrite_mentions;
use crate::access::Caller;

fn connector() -> Caller {
    Caller {
        credential_until: None,
        access: AccessContext {
            principal: Principal::Workload("connector".to_owned().try_into().unwrap()),
            github: None,
            groups: BTreeSet::new(),
            role_cap: BTreeSet::from([Permission::Read, Permission::Post]),
            delegated_cap: None,
        },
        can_create_board: false,
        profile: None,
        profile_details: None,
    }
}

fn profile(name: &str) -> ConnectorActor {
    ConnectorActor {
        handle: name.to_owned(),
        kind: ConnectorActorKind::Person.into(),
        profile: ActorProfile {
            name: name.into(),
            avatar: None,
            workflow_repository: None,
            workflow_repository_id: None,
        }
        .into(),
    }
}

#[test]
fn expansion_past_the_limit_is_cut_before_a_mention_and_never_keeps_raw_tokens() {
    let markdown = format!("{} @[generic:user:first] @[generic:user:last]", "a".repeat(9940));
    assert!(markdown.encode_utf16().count() <= 10000);
    let candidates = BTreeMap::from([
        ("generic:user:first".to_owned(), profile("First")),
        ("generic:user:last".to_owned(), profile("Last")),
    ]);
    let (output, actors) = rewrite_mentions(&connector(), "generic", &markdown, candidates).unwrap();
    assert!(output.encode_utf16().count() <= 10000);
    assert!(!output.contains("@[generic:"), "no raw token is left: {output}");
    assert_eq!(output, format!("{} @[connector+generic:user:first] ", "a".repeat(9940)));
    assert_eq!(
        actors.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["connector+generic:user:first"],
        "a mention cut off is not recorded"
    );
}

#[test]
fn an_escaped_literal_left_after_the_cut_does_not_keep_the_actor() {
    let markdown = format!(
        "{} \\@[connector+generic:user:last] @[generic:user:last]",
        "a".repeat(9947)
    );
    assert_eq!(markdown.encode_utf16().count(), 10000);
    let candidates = BTreeMap::from([("generic:user:last".to_owned(), profile("Last"))]);
    let (output, actors) = rewrite_mentions(&connector(), "generic", &markdown, candidates).unwrap();
    assert_eq!(
        output,
        format!("{} \\@[connector+generic:user:last] ", "a".repeat(9947)),
        "the live mention is cut and the escaped literal stays"
    );
    assert!(actors.is_empty(), "an escaped literal is not a mention: {actors:?}");
}
