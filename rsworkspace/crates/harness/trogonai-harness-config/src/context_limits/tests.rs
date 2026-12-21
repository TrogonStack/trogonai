use super::*;

#[test]
fn every_limit_starts_at_what_the_build_ships() {
    let limits = Limits::default();

    for name in Name::ALL {
        assert_eq!(limits.get(name).effective_bytes(), name.default_bytes());
        assert_eq!(limits.get(name).source, LimitSource::CompiledDefault);
    }
}

#[test]
fn every_limit_has_a_key_of_its_own_that_reads_back() {
    for name in Name::ALL {
        assert_eq!(Name::parse(name.key()), Some(name));
    }
    let keys: std::collections::BTreeSet<_> = Name::ALL.iter().map(|name| name.key()).collect();
    assert_eq!(keys.len(), Name::COUNT);
}

#[test]
fn a_key_that_is_not_written_the_way_it_is_stored_names_nothing() {
    assert_eq!(Name::parse("skill_chunk"), None);
    assert_eq!(Name::parse("Skill_Chunk_Bytes"), None);
    assert_eq!(Name::parse(" skill_chunk_bytes "), None);
    assert_eq!(Name::parse(""), None);
}

#[test]
fn an_override_names_a_limit_and_a_byte_count() {
    let parsed = parse_override("skill_chunk_bytes=4096").expect("a byte count");

    assert_eq!(parsed.name, Name::SkillChunkBytes);
    assert_eq!(parsed.limit, Limit::Bytes(4096));
    assert_eq!(parsed.limit.normal_bytes(), Some(4096));
}

#[test]
fn a_limit_switched_off_still_stops_at_the_ceiling() {
    let parsed = parse_override("mcp_description_bytes=off").expect("off");

    assert_eq!(parsed.limit, Limit::Off);
    assert_eq!(parsed.limit.normal_bytes(), None);
    assert_eq!(parsed.limit.effective_bytes(), EMERGENCY_CEILING_BYTES);
    assert_eq!(Limit::Bytes(usize::MAX).effective_bytes(), EMERGENCY_CEILING_BYTES);
}

#[test]
fn blanks_around_either_half_of_an_override_are_not_part_of_it() {
    let parsed = parse_override("  skill_file_bytes \t = \n OFF ").expect("off");

    assert_eq!(parsed.name, Name::SkillFileBytes);
    assert_eq!(parsed.limit, Limit::Off);
}

#[test]
fn an_override_missing_a_half_names_nothing_to_change() {
    for raw in ["skill_chunk_bytes", "=4096", "skill_chunk_bytes=", " = ", ""] {
        assert_eq!(parse_override(raw), Err(ContextLimitError::Malformed(raw.to_owned())));
    }
}

#[test]
fn an_override_for_a_limit_that_does_not_exist_is_refused_by_name() {
    assert_eq!(
        parse_override("wat=1"),
        Err(ContextLimitError::UnknownName("wat".to_owned()))
    );
}

#[test]
fn a_value_that_is_not_a_byte_count_is_refused_and_quoted_back() {
    assert_eq!(
        parse_override("skill_chunk_bytes=-1"),
        Err(ContextLimitError::NotALimit("`-1`".to_owned()))
    );
    assert_eq!(
        parse_override("skill_chunk_bytes=4 kb"),
        Err(ContextLimitError::NotALimit("`4 kb`".to_owned()))
    );
}

#[test]
fn flags_from_this_run_outrank_every_settings_file() {
    let mut limits = Limits::default();
    let mut from_file = Overrides::default();
    from_file.set(
        Name::SkillChunkBytes,
        Resolved {
            limit: Limit::Bytes(111),
            source: LimitSource::UserWorkspace,
        },
    );
    limits.apply(&from_file);
    limits.apply_command_line(&[parse_override("skill_chunk_bytes=333").expect("a count")]);

    assert_eq!(limits.get(Name::SkillChunkBytes).limit, Limit::Bytes(333));
    assert_eq!(limits.get(Name::SkillChunkBytes).source, LimitSource::CommandLine);
}

#[test]
fn a_limit_nobody_overrode_keeps_the_shipped_value_and_source() {
    let mut limits = Limits::default();
    let mut overrides = Overrides::default();
    overrides.set(
        Name::SkillChunkBytes,
        Resolved {
            limit: Limit::Off,
            source: LimitSource::UserGlobal,
        },
    );
    limits.apply(&overrides);

    assert_eq!(
        limits.get(Name::SkillFileBytes),
        Resolved::compiled_default(Name::SkillFileBytes)
    );
    assert_eq!(limits.get(Name::SkillChunkBytes).source, LimitSource::UserGlobal);
}

#[test]
fn a_settings_object_reads_byte_counts_and_off_alike() {
    let value = serde_json::json!({
        "skill_chunk_bytes": 4096,
        "mcp_description_bytes": "off",
        "skill_file_bytes": "2048",
    });
    let overrides = parse_json_object(&value).expect("three limits");

    assert_eq!(
        overrides.get(Name::SkillChunkBytes).map(|it| it.limit),
        Some(Limit::Bytes(4096))
    );
    assert_eq!(
        overrides.get(Name::McpDescriptionBytes).map(|it| it.limit),
        Some(Limit::Off)
    );
    assert_eq!(
        overrides.get(Name::SkillFileBytes).map(|it| it.limit),
        Some(Limit::Bytes(2048))
    );
    assert_eq!(overrides.get(Name::SkillCatalogBytes), None);
}

#[test]
fn a_settings_object_that_is_not_an_object_is_refused() {
    for value in [
        serde_json::json!(4096),
        serde_json::json!("off"),
        serde_json::json!([]),
        serde_json::json!(null),
    ] {
        assert_eq!(parse_json_object(&value), Err(ContextLimitError::NotAnObject));
    }
}

#[test]
fn a_settings_limit_that_is_not_a_byte_count_is_refused_by_what_it_was() {
    let cases = [
        (serde_json::json!({"skill_chunk_bytes": -1}), "`-1`"),
        (serde_json::json!({"skill_chunk_bytes": 1.5}), "`1.5`"),
        (serde_json::json!({"skill_chunk_bytes": true}), "a true or false"),
        (serde_json::json!({"skill_chunk_bytes": null}), "null"),
        (serde_json::json!({"skill_chunk_bytes": []}), "a list"),
        (serde_json::json!({"skill_chunk_bytes": {}}), "an object"),
    ];
    for (value, expected) in cases {
        assert_eq!(
            parse_json_object(&value),
            Err(ContextLimitError::NotALimit(expected.to_owned()))
        );
    }
}

#[test]
fn a_settings_key_that_names_no_limit_is_refused_rather_than_ignored() {
    let value = serde_json::json!({"skill_chunk_bytes": 1, "wat": 1});

    assert_eq!(
        parse_json_object(&value),
        Err(ContextLimitError::UnknownName("wat".to_owned()))
    );
}

#[test]
fn a_source_is_named_once_the_file_it_came_from_is_known() {
    let mut overrides = parse_json_object(&serde_json::json!({"skill_chunk_bytes": 1})).expect("one limit");
    assert_eq!(
        overrides.get(Name::SkillChunkBytes).map(|it| it.source),
        Some(LimitSource::CompiledDefault)
    );

    overrides.retag(LimitSource::UserWorkspace);

    assert_eq!(
        overrides.get(Name::SkillChunkBytes).map(|it| it.source),
        Some(LimitSource::UserWorkspace)
    );
    assert_eq!(overrides.get(Name::SkillFileBytes), None);
}

#[test]
fn a_workspace_setting_replaces_the_global_one_it_names_and_no_other() {
    let mut merged =
        parse_json_object(&serde_json::json!({"skill_chunk_bytes": 1, "skill_file_bytes": 2})).expect("two limits");
    merged.retag(LimitSource::UserGlobal);
    let mut incoming = parse_json_object(&serde_json::json!({"skill_chunk_bytes": 9})).expect("one limit");
    incoming.retag(LimitSource::UserWorkspace);
    merged.merge(&incoming);

    assert_eq!(
        merged.get(Name::SkillChunkBytes),
        Some(Resolved {
            limit: Limit::Bytes(9),
            source: LimitSource::UserWorkspace,
        })
    );
    assert_eq!(
        merged.get(Name::SkillFileBytes),
        Some(Resolved {
            limit: Limit::Bytes(2),
            source: LimitSource::UserGlobal,
        })
    );
}

#[test]
fn the_searchable_span_of_server_instructions_agrees_with_the_mcp_runtime() {
    assert_eq!(
        Name::McpServerInstructionsBytes.default_bytes(),
        trogonai_harness_mcp::server_runtime::MCP_SERVER_INSTRUCTION_SEARCH_BYTES,
    );
}

#[test]
fn every_source_says_where_to_go_to_change_a_limit() {
    assert_eq!(LimitSource::CompiledDefault.label(), "compiled default");
    assert_eq!(LimitSource::UserGlobal.label(), "global settings");
    assert_eq!(LimitSource::UserWorkspace.label(), "workspace settings");
    assert_eq!(LimitSource::CommandLine.label(), "command line");
}
