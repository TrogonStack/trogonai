use async_nats::jetstream::stream::{DiscardPolicy, RetentionPolicy, StorageType};

use crate::acp_prefix::AcpPrefix;
use crate::constants::{CLIENT_OPS_MAX_AGE, DEFAULT_STREAM_MAX_AGE};
use crate::nats::{AcpStream, retired_stream_names};

fn p(s: &str) -> AcpPrefix {
    AcpPrefix::new(s).expect("test prefix")
}

#[test]
fn stream_names_use_uppercase_prefix() {
    let prefix = p("acp");
    assert_eq!(AcpStream::Commands.stream_name(&prefix), "ACP_COMMANDS");
    assert_eq!(AcpStream::Responses.stream_name(&prefix), "ACP_RESPONSES");
    assert_eq!(AcpStream::ClientOps.stream_name(&prefix), "ACP_CLIENT_OPS");
    assert_eq!(AcpStream::Global.stream_name(&prefix), "ACP_GLOBAL");
    assert_eq!(AcpStream::GlobalExt.stream_name(&prefix), "ACP_GLOBAL_EXT");
}

#[test]
fn stream_names_with_custom_prefix() {
    let prefix = p("myapp");
    assert_eq!(AcpStream::Commands.stream_name(&prefix), "MYAPP_COMMANDS");
    assert_eq!(AcpStream::Responses.stream_name(&prefix), "MYAPP_RESPONSES");
}

#[test]
fn stream_names_normalize_dots_to_underscores() {
    let prefix = p("my.multi.part");
    assert_eq!(AcpStream::Commands.stream_name(&prefix), "MY_MULTI_PART_COMMANDS");
    assert_eq!(AcpStream::Global.stream_name(&prefix), "MY_MULTI_PART_GLOBAL");
}

#[test]
fn commands_subjects_are_session_scoped_only() {
    let config = AcpStream::Commands.config(&p("acp"));
    assert!(!config.subjects.contains(&"acp.v1.global.agent.>".to_string()));
    assert!(config.subjects.contains(&"acp.v1.session.*.agent.prompt".to_string()));
    assert!(config.subjects.contains(&"acp.v1.session.*.agent.fork".to_string()));
    assert!(config.subjects.contains(&"acp.v1.session.*.agent.close".to_string()));
}

#[test]
fn commands_excludes_ext_subjects() {
    let config = AcpStream::Commands.config(&p("acp"));
    assert!(!config.subjects.iter().any(|s| s.contains("ext")));
}

#[test]
fn responses_subjects() {
    let config = AcpStream::Responses.config(&p("acp"));
    assert!(config.subjects.contains(&"acp.v1.session.*.agent.response".to_string()));
    assert!(
        !config.subjects.iter().any(|s| s.contains("prompt.response")),
        "prompt responses collapsed into the plain response subject"
    );
    assert!(
        config
            .subjects
            .contains(&"acp.v1.session.*.agent.ext.ready".to_string())
    );
    assert!(
        config
            .subjects
            .contains(&"acp.v1.session.*.agent.cancelled".to_string())
    );
}

#[test]
fn client_ops_subjects() {
    let config = AcpStream::ClientOps.config(&p("acp"));
    assert_eq!(
        config.subjects,
        vec![
            "acp.v1.session.*.client.session.update",
            "acp.v1.session.*.client.elicitation.complete",
        ]
    );
}

#[test]
fn all_streams_use_file_storage() {
    let prefix = p("acp");
    for stream in AcpStream::ALL {
        assert_eq!(stream.config(&prefix).storage, StorageType::File);
    }
}

#[test]
fn client_ops_keeps_an_hour_and_the_rest_keep_30_days() {
    let prefix = p("acp");
    for stream in AcpStream::ALL {
        let expected = if stream == AcpStream::ClientOps {
            CLIENT_OPS_MAX_AGE
        } else {
            DEFAULT_STREAM_MAX_AGE
        };
        assert_eq!(stream.config(&prefix).max_age, expected, "{stream}");
    }
}

#[test]
fn all_streams_use_discard_old() {
    for config in AcpStream::all_configs(&p("acp")) {
        assert_eq!(config.discard, DiscardPolicy::Old);
    }
}

#[test]
fn commands_is_a_work_queue_and_the_rest_keep_limits() {
    for config in AcpStream::all_configs(&p("acp")) {
        let expected = if config.name == AcpStream::Commands.stream_name(&p("acp")) {
            RetentionPolicy::WorkQueue
        } else {
            RetentionPolicy::Limits
        };
        assert_eq!(config.retention, expected, "{}", config.name);
    }
}

#[test]
fn responses_stream_name_formats_correctly() {
    assert_eq!(AcpStream::Responses.stream_name(&p("acp")), "ACP_RESPONSES");
    assert_eq!(AcpStream::Responses.stream_name(&p("myapp")), "MYAPP_RESPONSES");
}

#[test]
fn commands_stream_name_formats_correctly() {
    assert_eq!(AcpStream::Commands.stream_name(&p("acp")), "ACP_COMMANDS");
    assert_eq!(AcpStream::Commands.stream_name(&p("myapp")), "MYAPP_COMMANDS");
}

#[test]
fn global_stream_name_formats_correctly() {
    assert_eq!(AcpStream::Global.stream_name(&p("acp")), "ACP_GLOBAL");
    assert_eq!(AcpStream::Global.stream_name(&p("myapp")), "MYAPP_GLOBAL");
}

#[test]
fn global_subjects_include_expected() {
    let config = AcpStream::Global.config(&p("acp"));
    assert!(config.subjects.contains(&"acp.v1.global.agent.initialize".to_string()));
    assert!(
        config
            .subjects
            .contains(&"acp.v1.global.agent.authenticate".to_string())
    );
    assert!(config.subjects.contains(&"acp.v1.global.agent.logout".to_string()));
    assert!(config.subjects.contains(&"acp.v1.global.agent.session.new".to_string()));
}

#[test]
fn global_excludes_session_list_and_ext() {
    let config = AcpStream::Global.config(&p("acp"));
    assert!(
        !config
            .subjects
            .contains(&"acp.v1.global.agent.session.list".to_string())
    );
    assert!(!config.subjects.contains(&"acp.v1.global.agent.>".to_string()));
    assert!(!config.subjects.contains(&"acp.v1.global.agent.ext.>".to_string()));
}

#[test]
fn global_ext_subjects() {
    let config = AcpStream::GlobalExt.config(&p("acp"));
    assert_eq!(config.subjects, vec!["acp.v1.global.agent.ext.>"]);
}

#[test]
fn global_ext_stream_name_formats_correctly() {
    assert_eq!(AcpStream::GlobalExt.stream_name(&p("acp")), "ACP_GLOBAL_EXT");
    assert_eq!(AcpStream::GlobalExt.stream_name(&p("myapp")), "MYAPP_GLOBAL_EXT");
}

#[test]
fn all_configs_returns_five_streams() {
    assert_eq!(AcpStream::all_configs(&p("acp")).len(), 5);
}

fn nats_pattern_matches(pattern: &str, subject: &str) -> bool {
    let pattern_tokens: Vec<&str> = pattern.split('.').collect();
    let subject_tokens: Vec<&str> = subject.split('.').collect();

    let mut pi = 0;
    let mut si = 0;
    while pi < pattern_tokens.len() && si < subject_tokens.len() {
        match pattern_tokens[pi] {
            ">" => return true,
            "*" => {
                pi += 1;
                si += 1;
            }
            token => {
                if token != subject_tokens[si] {
                    return false;
                }
                pi += 1;
                si += 1;
            }
        }
    }
    pi == pattern_tokens.len() && si == subject_tokens.len()
}

#[test]
fn session_list_not_captured_by_any_stream() {
    let prefix = p("acp");
    let session_list_subject = "acp.v1.global.agent.session.list";
    for stream in AcpStream::ALL {
        for pattern in stream.subject_patterns(&prefix) {
            assert!(
                !nats_pattern_matches(&pattern, session_list_subject),
                "stream {} pattern {pattern} would capture session.list",
                stream
            );
        }
    }
}

#[test]
fn no_subject_overlaps_between_streams() {
    let configs = AcpStream::all_configs(&p("acp"));
    let all_subjects: Vec<&String> = configs.iter().flat_map(|c| &c.subjects).collect();

    for (i, a) in all_subjects.iter().enumerate() {
        for (j, b) in all_subjects.iter().enumerate() {
            if i != j {
                assert_ne!(a, b, "duplicate subject: {a}");
            }
        }
    }
}

#[test]
fn retired_stream_names_follow_the_same_naming_as_provisioned_ones() {
    assert_eq!(retired_stream_names(&p("acp")), vec!["ACP_NOTIFICATIONS".to_owned()]);
    assert_eq!(
        retired_stream_names(&p("my.multi.part")),
        vec!["MY_MULTI_PART_NOTIFICATIONS".to_owned()]
    );
}

#[test]
fn no_retired_stream_is_still_provisioned() {
    let prefix = p("acp");
    let live: Vec<String> = AcpStream::ALL.iter().map(|s| s.stream_name(&prefix)).collect();
    for retired in retired_stream_names(&prefix) {
        assert!(
            !live.contains(&retired),
            "{retired} is listed as retired but the provisioner still creates it"
        );
    }
}

#[test]
fn schema_1_15_session_commands_are_captured_without_widening_stream_scope() {
    let patterns = AcpStream::Commands.subject_patterns(&p("acp"));
    for method in ["archive", "unarchive", "status", "set_title"] {
        let expected = format!("acp.v1.session.*.agent.{method}");
        assert!(patterns.contains(&expected));
        assert!(!nats_pattern_matches(&expected, "acp.v1.global.agent.auth.status"));
        assert!(!nats_pattern_matches(&expected, "acp.v1.global.agent.quota.status"));
        assert!(!nats_pattern_matches(
            &expected,
            "acp.v1.session.s1.client.session.update"
        ));
        assert!(!nats_pattern_matches(&expected, "acp.v1.session.s1.agent.ext.custom"));
    }
}
