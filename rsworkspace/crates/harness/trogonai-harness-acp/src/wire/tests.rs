use super::*;
use trogonai_harness_host::memory::FixedEntropy;

#[test]
fn a_message_id_is_thirty_two_lowercase_hex_digits() {
    let id = generate_message_id(&FixedEntropy::repeating([0xab_u8]));
    assert_eq!(id.len(), 32);
    assert!(id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert_eq!(id, "abababababababababababababababab");
}

/// The params a client would have sent, from the JSON text of them.
fn value(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).expect("the fixture is JSON")
}

#[test]
fn every_method_a_version_one_client_can_call_is_recognized() {
    assert_eq!(
        AcpMethod::Initialize,
        AcpMethod::parse(ProtocolVersion::V1, "initialize")
    );
    assert_eq!(
        AcpMethod::SessionCancel,
        AcpMethod::parse(ProtocolVersion::V1, "session/cancel")
    );
    assert_eq!(
        AcpMethod::SessionNew,
        AcpMethod::parse(ProtocolVersion::V1, "session/new")
    );
    assert_eq!(
        AcpMethod::SessionLoad,
        AcpMethod::parse(ProtocolVersion::V1, "session/load")
    );
    assert_eq!(
        AcpMethod::SessionResume,
        AcpMethod::parse(ProtocolVersion::V1, "session/resume")
    );
    assert_eq!(
        AcpMethod::SessionClose,
        AcpMethod::parse(ProtocolVersion::V1, "session/close")
    );
    assert_eq!(
        AcpMethod::SessionList,
        AcpMethod::parse(ProtocolVersion::V1, "session/list")
    );
    assert_eq!(
        AcpMethod::SessionPrompt,
        AcpMethod::parse(ProtocolVersion::V1, "session/prompt")
    );
    assert_eq!(
        AcpMethod::SessionSetConfigOption,
        AcpMethod::parse(ProtocolVersion::V1, "session/set_config_option")
    );
    assert_eq!(
        AcpMethod::SessionSetMode,
        AcpMethod::parse(ProtocolVersion::V1, "session/set_mode")
    );
    assert_eq!(
        AcpMethod::RequestCancel,
        AcpMethod::parse(ProtocolVersion::V1, "$/cancel_request")
    );
    assert_eq!(
        AcpMethod::LibtrogonaiCheckpoint,
        AcpMethod::parse(ProtocolVersion::V1, "libtrogonai/checkpoint")
    );
    assert_eq!(
        AcpMethod::LibtrogonaiRestore,
        AcpMethod::parse(ProtocolVersion::V1, "libtrogonai/restore")
    );
    assert_eq!(
        AcpMethod::LibtrogonaiNew,
        AcpMethod::parse(ProtocolVersion::V1, "libtrogonai/new")
    );
    assert_eq!(
        AcpMethod::Unknown,
        AcpMethod::parse(ProtocolVersion::V1, "workspace/unknown")
    );
}

#[test]
fn each_libtrogonai_method_is_reached_by_its_extension_name_and_its_older_name() {
    for (name, method) in [
        ("checkpoint", AcpMethod::LibtrogonaiCheckpoint),
        ("restore", AcpMethod::LibtrogonaiRestore),
        ("steer", AcpMethod::LibtrogonaiSteer),
        ("fork", AcpMethod::LibtrogonaiFork),
        ("new", AcpMethod::LibtrogonaiNew),
    ] {
        for version in [ProtocolVersion::V1, ProtocolVersion::V2] {
            assert_eq!(
                method,
                AcpMethod::parse(version, &format!("_libtrogonai/{name}")),
                "{version:?} _libtrogonai/{name}"
            );
            assert_eq!(
                method,
                AcpMethod::parse(version, &format!("libtrogonai/{name}")),
                "{version:?} libtrogonai/{name}"
            );
        }
    }
    for version in [ProtocolVersion::V1, ProtocolVersion::V2] {
        assert_eq!(
            AcpMethod::LibtrogonaiWake,
            AcpMethod::parse(version, "_libtrogonai/wake"),
            "{version:?} _libtrogonai/wake"
        );
        assert_eq!(
            AcpMethod::Unknown,
            AcpMethod::parse(version, "libtrogonai/wake"),
            "a new method has no older name"
        );
    }
    assert_eq!(
        AcpMethod::Unknown,
        AcpMethod::parse(ProtocolVersion::V1, "_libtrogonai/unknown")
    );
}

#[test]
fn libtrogonai_methods_are_named_as_such() {
    assert!(AcpMethod::LibtrogonaiCheckpoint.is_libtrogonai());
    assert!(AcpMethod::LibtrogonaiRestore.is_libtrogonai());
    assert!(AcpMethod::LibtrogonaiNew.is_libtrogonai());
    assert!(!AcpMethod::SessionNew.is_libtrogonai());
    assert!(!AcpMethod::Unknown.is_libtrogonai());
}

#[test]
fn initialize_request_records_session_notices_when_the_client_shows_them() {
    let shows = |capabilities: &str| {
        parse_initialize_request(
            Some(&value(&format!(
                "{{\"protocolVersion\":1,\"clientCapabilities\":{capabilities}}}"
            ))),
            false,
            SessionMethods::ALL,
        )
        .expect("valid request")
        .client_notices
    };

    assert!(shows("{\"session\":{\"notices\":{}}}"));
    assert!(!shows("{\"session\":{\"notices\":null}}"));
    assert!(!shows("{\"session\":{\"notices\":false}}"));
    assert!(!shows("{\"session\":{\"notices\":true}}"));
    assert!(!shows("{\"session\":{}}"));
    assert!(!shows("{}"));
}

/// Parses `raw` as an ordinary client's `initialize`, served by an arm
/// that answers every session method.
fn initialize(raw: &str) -> Result<InitializeRequest, InitializeRefusalError> {
    parse_initialize_request(Some(&value(raw)), false, SessionMethods::ALL)
}

#[test]
fn initialize_request_validation_requires_a_uint16_protocol_version() {
    let valid =
        initialize("{\"protocolVersion\":1,\"clientCapabilities\":{\"fs\":{\"readTextFile\":true},\"terminal\":true}}")
            .expect("valid request");
    assert!(valid.client_fs_read);
    assert!(!valid.client_fs_write);
    assert!(valid.client_terminal);

    initialize("{\"protocolVersion\":1}").expect("boundary low");
    initialize("{\"protocolVersion\":2}").expect("ordinary");
    initialize("{\"protocolVersion\":65535}").expect("boundary high");

    let cases = [
        None,
        Some(value("{}")),
        Some(value("[]")),
        Some(value("{\"protocolVersion\":\"one\"}")),
        Some(value("{\"protocolVersion\":-1}")),
        Some(value("{\"protocolVersion\":70000}")),
    ];
    for params in cases {
        assert_eq!(
            parse_initialize_request(params.as_ref(), false, SessionMethods::ALL),
            Err(InitializeRefusalError::InvalidParams),
            "{params:?}"
        );
    }
}

#[test]
fn libtrogonai_host_tools_are_parsed_only_when_allowed() {
    let params = value(
        "{\"protocolVersion\":1,\"clientCapabilities\":{\"libtrogonai\":{\"tools\":[{\"name\":\"lookup\",\"description\":\"Lookup\",\"inputSchema\":{\"type\":\"object\"}}],\"instructions\":\"Be concise.\"}}}",
    );
    let ignored = parse_initialize_request(Some(&params), false, SessionMethods::ALL).expect("ordinary initialize");
    assert!(ignored.host_tools_manifest.is_none());
    assert!(ignored.host_instructions.is_empty());

    let parsed = initialize_allowing_libtrogonai(&params.to_string());
    assert_eq!(
        Some(serde_json::json!([{
            "name": "lookup",
            "description": "Lookup",
            "inputSchema": {"type": "object"}
        }])),
        parsed.host_tools_manifest
    );
    assert_eq!("Be concise.", parsed.host_instructions);
}

#[test]
fn libtrogonai_host_tools_are_read_from_meta_in_either_revision() {
    for (version, member) in [(1, "clientCapabilities"), (2, "capabilities")] {
        let raw = serde_json::json!({
            "protocolVersion": version,
            member: {"_meta": {"libtrogonai": {
                "tools": [{"name": "lookup"}],
                "instructions": "Be concise."
            }}}
        })
        .to_string();
        let parsed = initialize_allowing_libtrogonai(&raw);
        assert_eq!(
            Some(serde_json::json!([{"name": "lookup"}])),
            parsed.host_tools_manifest,
            "{raw}"
        );
        assert_eq!("Be concise.", parsed.host_instructions, "{raw}");
    }
}

#[test]
fn libtrogonai_capabilities_under_meta_replace_the_top_level_ones() {
    let parsed = initialize_allowing_libtrogonai(
        "{\"protocolVersion\":1,\"clientCapabilities\":{\"libtrogonai\":{\"tools\":[{\"name\":\"old\"}],\"instructions\":\"Old.\"},\"_meta\":{\"libtrogonai\":{\"tools\":[{\"name\":\"new\"}]}}}}",
    );
    assert_eq!(Some(serde_json::json!([{"name": "new"}])), parsed.host_tools_manifest);
    assert!(
        parsed.host_instructions.is_empty(),
        "the top-level instructions are not merged in"
    );
}

#[test]
fn top_level_libtrogonai_capabilities_are_read_beside_unrelated_meta() {
    let parsed = initialize_allowing_libtrogonai(
        "{\"protocolVersion\":1,\"clientCapabilities\":{\"libtrogonai\":{\"tools\":[{\"name\":\"lookup\"}]},\"_meta\":{\"traceparent\":\"00\"}}}",
    );
    assert_eq!(
        Some(serde_json::json!([{"name": "lookup"}])),
        parsed.host_tools_manifest
    );
}

fn initialize_allowing_libtrogonai(raw: &str) -> InitializeRequest {
    parse_initialize_request(Some(&value(raw)), true, SessionMethods::ALL).expect("kernel initialize")
}

/// ACP only sends `elicitation/create` in a mode the client advertised.
/// `parse_acp_capabilities` is the reader; this is the request it is
/// reached from, so a client that named both modes, one mode, or none
/// has to come out the same way on `InitializeRequest`.
#[test]
fn initialize_reads_the_elicitation_modes_the_client_advertised() {
    let none = initialize("{\"protocolVersion\":1}").expect("ordinary initialize");
    assert_eq!(none.client_elicitation, Capabilities::default());

    let both = initialize("{\"protocolVersion\":1,\"clientCapabilities\":{\"elicitation\":{\"form\":{},\"url\":{}}}}")
        .expect("initialize with both modes");
    assert_eq!(both.client_elicitation, Capabilities { form: true, url: true });

    let form_only = initialize("{\"protocolVersion\":1,\"clientCapabilities\":{\"elicitation\":{\"form\":{}}}}")
        .expect("initialize with form only");
    assert_eq!(form_only.client_elicitation, Capabilities { form: true, url: false });
}

#[test]
fn a_client_is_answered_with_the_newest_revision_at_or_below_its_offer() {
    assert_eq!(
        ProtocolVersion::negotiate(1, SessionMethods::ALL),
        Ok(ProtocolVersion::V1)
    );
    for offered in [2, 3, u16::MAX] {
        assert_eq!(
            ProtocolVersion::negotiate(offered, SessionMethods::ALL),
            Ok(ProtocolVersion::V2),
            "offered {offered}"
        );
    }
    assert_eq!(ProtocolVersion::LATEST.number(), 2);
}

#[test]
fn an_offer_below_every_revision_is_refused_with_the_ones_that_are_supported() {
    assert_eq!(
        ProtocolVersion::negotiate(0, SessionMethods::ALL),
        Err(UnsupportedProtocolVersionError {
            requested: 0,
            supported: vec![1, 2],
        })
    );
}

#[test]
fn version_two_is_settled_only_by_an_arm_that_lists_resumes_and_closes_sessions() {
    let both = [ProtocolVersion::V1, ProtocolVersion::V2];
    assert_eq!(
        ProtocolVersion::settle(&both, 2, SessionMethods::ALL),
        Ok(ProtocolVersion::V2)
    );
    assert_eq!(
        ProtocolVersion::settle(&both, 3, SessionMethods::ALL),
        Ok(ProtocolVersion::V2)
    );
    assert_eq!(
        ProtocolVersion::settle(&both, 1, SessionMethods::ALL),
        Ok(ProtocolVersion::V1)
    );
    for missing in [
        SessionMethods {
            list: false,
            ..SessionMethods::ALL
        },
        SessionMethods {
            resume: false,
            ..SessionMethods::ALL
        },
        SessionMethods {
            close: false,
            ..SessionMethods::ALL
        },
    ] {
        assert_eq!(
            ProtocolVersion::settle(&both, 2, missing),
            Ok(ProtocolVersion::V1),
            "{missing:?}"
        );
    }
    // `session/load` is not in version 2, so an arm without it loses nothing.
    assert_eq!(
        ProtocolVersion::settle(
            &both,
            2,
            SessionMethods {
                load: false,
                ..SessionMethods::ALL
            }
        ),
        Ok(ProtocolVersion::V2)
    );
    assert_eq!(
        ProtocolVersion::settle(&[ProtocolVersion::V2], 2, SessionMethods::NONE),
        Err(UnsupportedProtocolVersionError {
            requested: 2,
            supported: vec![],
        })
    );
}

#[test]
fn a_version_two_offer_is_read_from_its_own_capabilities() {
    let request = initialize(
            "{\"protocolVersion\":2,\"info\":{\"name\":\"editor\",\"version\":\"1\"},\"capabilities\":{\"elicitation\":{\"form\":{}}},\"clientCapabilities\":{\"fs\":{\"readTextFile\":true,\"writeTextFile\":true},\"terminal\":true,\"elicitation\":{\"url\":{}}}}",
        )
        .expect("a version 2 initialize");

    assert_eq!(request.client_elicitation, Capabilities { form: true, url: false });
    assert!(!request.client_fs_read);
    assert!(!request.client_fs_write);
    assert!(!request.client_terminal);
    assert!(request.client_notices);
}

#[test]
fn an_offer_newer_than_any_known_revision_is_read_as_the_newest_one() {
    let request = initialize(
            "{\"protocolVersion\":3,\"capabilities\":{\"elicitation\":{\"url\":{}},\"somethingNew\":{\"x\":[1]}},\"somethingElse\":7}",
        )
        .expect("a version 3 initialize");

    assert!(request.client_elicitation.url);
    assert!(request.client_notices);
}

#[test]
fn version_two_answers_neither_session_load_nor_set_mode() {
    assert_eq!(
        AcpMethod::Unknown,
        AcpMethod::parse(ProtocolVersion::V2, "session/load")
    );
    assert_eq!(
        AcpMethod::Unknown,
        AcpMethod::parse(ProtocolVersion::V2, "session/set_mode")
    );
    for (name, method) in [
        ("session/resume", AcpMethod::SessionResume),
        ("session/close", AcpMethod::SessionClose),
        ("session/list", AcpMethod::SessionList),
        ("session/set_config_option", AcpMethod::SessionSetConfigOption),
    ] {
        assert_eq!(method, AcpMethod::parse(ProtocolVersion::V2, name));
    }
}

#[test]
fn version_two_has_no_answer_for_a_turn_that_ended() {
    assert_eq!(prompt_response(ProtocolVersion::V2, StopReason::EndTurn, None), None);
    assert!(prompt_response(ProtocolVersion::V1, StopReason::EndTurn, None).is_some());
}

#[test]
fn the_initialize_response_is_written_in_the_negotiated_revision() {
    let rendered: serde_json::Value = serde_json::from_str(&initialize_response(
        ProtocolVersion::V1,
        "0.1.2",
        true,
        SessionMethods::ALL,
    ))
    .expect("the response is JSON");

    assert_eq!(rendered["protocolVersion"], ProtocolVersion::V1.number());
}
