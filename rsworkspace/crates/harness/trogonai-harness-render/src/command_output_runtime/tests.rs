use super::*;

#[test]
fn batched_plain_output_retains_the_exact_prefix_and_overflow_record_identity() {
    let mut runtime = CommandOutputRuntime {
        max_retained_transcript_bytes: command_output_line_retained_bytes(3),
        ..Default::default()
    };
    let first = write_command_output_chunk_detached(
        &mut runtime,
        Styles::default(),
        None,
        Stream::Stdout,
        b"abcdef",
        true,
        7,
    )
    .expect("initial plaintext is admitted");
    let block = &runtime.command_output_blocks[0];
    assert_eq!(block.lines.len(), 1);
    assert_eq!(block.lines[0].text, b"abc");
    assert_eq!(block.lines[0].entry_id, first);
    assert_eq!(block.lines[0].record_ordinal, 0);
    assert_eq!(block.retained_text_bytes, 3);
    assert!(block.retention_overflow);
    assert_eq!(block.overflow_line_index, Some(0));
    assert_eq!(block.total_lines, 1);

    write_command_output_chunk_detached(
        &mut runtime,
        Styles::default(),
        None,
        Stream::Stdout,
        b"more ignored plaintext",
        true,
        8,
    )
    .expect("overflow stays bounded");
    assert_eq!(runtime.command_output_blocks[0].lines[0].text, b"abc");
    write_command_output_chunk_detached(
        &mut runtime,
        Styles::default(),
        None,
        Stream::Stdout,
        b"\rxy\n",
        true,
        9,
    )
    .expect("carriage return rewrites the same record");
    let block = &runtime.command_output_blocks[0];
    assert_eq!(block.lines[0].text, b"xy");
    assert_eq!(block.lines[0].entry_id, first);
    assert_eq!(block.lines[0].record_ordinal, 0);
    assert!(block.lines[0].terminated);
    assert_eq!(block.retained_text_bytes, 2);
    assert!(!block.retention_overflow);
    assert_eq!(block.total_lines, 1);
}

#[test]
fn batched_plain_output_preserves_atomic_escape_and_utf8_retention() {
    for (raw, projection) in [
        (b"a\0b".as_slice(), "\\x00"),
        (b"a\xc2\x80b", "\\u{0080}"),
        (b"a\xe2\x82\xacb", "\u{20ac}"),
    ] {
        for available in 0..=projection.len() + 1 {
            let mut runtime = CommandOutputRuntime {
                max_retained_transcript_bytes: command_output_line_retained_bytes(1 + available),
                ..Default::default()
            };
            write_command_output_chunk_detached(&mut runtime, Styles::default(), None, Stream::Stdout, raw, true, 0)
                .expect("raw output reaches retained decoder");
            let mut expected = "a".to_owned();
            if available >= projection.len() {
                expected.push_str(projection);
                if available > projection.len() {
                    expected.push('b');
                }
            }
            let block = &runtime.command_output_blocks[0];
            assert_eq!(
                block.lines[0].text,
                expected.as_bytes(),
                "raw={raw:?}, available={available}"
            );
            assert_eq!(block.retained_text_bytes, expected.len());
            assert_eq!(block.retention_overflow, available <= projection.len());
        }
    }
}

#[test]
fn batched_plain_output_matches_bytewise_retention_across_every_split() {
    for raw in [
        b"abcdef\rxy\nlast".as_slice(),
        b"a\0b\xc2\x80tail\nend",
        b"\xe2\x82\xacabcdef\r\nnext\x1b[31mred",
    ] {
        for available in 0..=12 {
            let cap = command_output_line_retained_bytes(available);
            let mut expected = CommandOutputRuntime {
                max_retained_transcript_bytes: cap,
                ..Default::default()
            };
            for byte in raw.chunks(1) {
                write_command_output_chunk_detached(
                    &mut expected,
                    Styles::default(),
                    None,
                    Stream::Stdout,
                    byte,
                    true,
                    0,
                )
                .expect("bytewise reference is admitted");
            }
            for split in 0..=raw.len() {
                let mut actual = CommandOutputRuntime {
                    max_retained_transcript_bytes: cap,
                    ..Default::default()
                };
                for chunk in [&raw[..split], &raw[split..]] {
                    write_command_output_chunk_detached(
                        &mut actual,
                        Styles::default(),
                        None,
                        Stream::Stdout,
                        chunk,
                        true,
                        0,
                    )
                    .expect("split reference is admitted");
                }
                assert_eq!(actual.entries, expected.entries);
                let left = &actual.command_output_blocks[0];
                let right = &expected.command_output_blocks[0];
                assert_eq!(left.total_lines, right.total_lines);
                assert_eq!(left.retained_text_bytes, right.retained_text_bytes);
                assert_eq!(left.retention_overflow, right.retention_overflow);
                assert_eq!(left.overflow_line_index, right.overflow_line_index);
                assert_eq!(left.live_entry_ids, right.live_entry_ids);
                assert_eq!(left.lines.len(), right.lines.len());
                for (left, right) in left.lines.iter().zip(&right.lines) {
                    assert_eq!(
                        (
                            left.stream,
                            &left.text,
                            left.record_ordinal,
                            left.entry_id,
                            left.terminated,
                            left.visible
                        ),
                        (
                            right.stream,
                            &right.text,
                            right.record_ordinal,
                            right.entry_id,
                            right.terminated,
                            right.visible
                        ),
                        "raw={raw:?}, available={available}, split={split}"
                    );
                }
            }
        }
    }
}

fn styles() -> Styles<'static> {
    Styles {
        reset_style: b"<reset>",
        dim_style: b"<dim>",
        ..Styles::default()
    }
}

#[test]
fn syncing_sparse_command_entries_keeps_the_first_raw_match_and_unrelated_rows() {
    let raw = |id, bytes: &[u8]| TranscriptEntry::RawBytes {
        id,
        created_at_ms: 1,
        inline_hidden: false,
        bytes: bytes.to_vec(),
        class: RawEntryClass::CommandOutput,
        lifecycle_pinned: false,
    };
    let mut runtime = CommandOutputRuntime {
        entries: EntryLog::from_vec(vec![
            TranscriptEntry::UserTurn {
                id: 100,
                created_at_ms: 1,
                inline_hidden: false,
                turn: trogonai_harness_types::UserTurn::new("keep non-raw collision"),
                skill_tokens: Vec::new(),
            },
            raw(7, b"keep unrelated"),
            raw(100, b""),
            raw(900, b""),
            raw(100, b"keep later raw duplicate"),
        ]),
        command_output_blocks: vec![CommandOutputBlock {
            total_lines: 2,
            lines: vec![
                CommandOutputLine {
                    text: b"first".to_vec(),
                    entry_id: Some(100),
                    terminated: true,
                    ..Default::default()
                },
                CommandOutputLine {
                    text: b"second".to_vec(),
                    entry_id: Some(900),
                    terminated: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(sync_command_output_block_entries(&mut runtime));
    for (index, wanted) in [
        (1, b"keep unrelated".as_slice()),
        (4, b"keep later raw duplicate".as_slice()),
    ] {
        let TranscriptEntry::RawBytes { bytes, .. } = &runtime.entries[index] else {
            panic!("retained raw entry")
        };
        assert_eq!(bytes, wanted);
    }
    for (index, wanted) in [(2, "first"), (3, "second")] {
        let TranscriptEntry::RawBytes { bytes, .. } = &runtime.entries[index] else {
            panic!("command output entry")
        };
        assert!(String::from_utf8_lossy(bytes).contains(wanted));
    }
    let TranscriptEntry::UserTurn { turn, .. } = &runtime.entries[0] else {
        panic!("non-raw entry")
    };
    assert_eq!(turn.text, "keep non-raw collision");
    assert!(!sync_command_output_block_entries(&mut runtime));
}

#[test]
fn syncing_command_blocks_preserves_order_and_ignores_missing_and_non_raw_targets() {
    let raw = |id, text: &str| TranscriptEntry::RawBytes {
        id,
        created_at_ms: 1,
        inline_hidden: false,
        bytes: text.as_bytes().to_vec(),
        class: RawEntryClass::UnknownRaw,
        lifecycle_pinned: false,
    };
    let block = |lines: &[(u32, &str)]| CommandOutputBlock {
        total_lines: lines.len(),
        lines: lines
            .iter()
            .map(|(id, text)| CommandOutputLine {
                text: text.as_bytes().to_vec(),
                entry_id: Some(*id),
                terminated: true,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let mut runtime = CommandOutputRuntime {
        entries: EntryLog::from_vec(vec![
            raw(3, "third original"),
            TranscriptEntry::UserTurn {
                id: 1,
                created_at_ms: 1,
                inline_hidden: false,
                turn: trogonai_harness_types::UserTurn::new("preserved prompt"),
                skill_tokens: Vec::new(),
            },
            raw(1, "first original"),
            raw(2, "unrelated"),
            raw(1, "later duplicate"),
        ]),
        command_output_blocks: vec![
            block(&[(3, "third projected"), (1, "earlier block")]),
            block(&[(1, "last block"), (u32::MAX, "missing target")]),
        ],
        ..Default::default()
    };
    assert!(sync_command_output_block_entries(&mut runtime));
    let TranscriptEntry::UserTurn { turn, .. } = &runtime.entries[1] else {
        panic!("retained user prompt")
    };
    assert_eq!(turn.text, "preserved prompt");
    for (index, expected) in [(0, "third projected"), (2, "last block")] {
        let TranscriptEntry::RawBytes { bytes, class, .. } = &runtime.entries[index] else {
            panic!("projected raw entry")
        };
        assert!(String::from_utf8_lossy(bytes).contains(expected));
        assert_eq!(*class, RawEntryClass::CommandOutput);
    }
    for (index, expected) in [(3, "unrelated"), (4, "later duplicate")] {
        let TranscriptEntry::RawBytes { bytes, class, .. } = &runtime.entries[index] else {
            panic!("unrelated raw entry")
        };
        assert_eq!(bytes, expected.as_bytes());
        assert_eq!(*class, RawEntryClass::UnknownRaw);
    }
}

#[test]
fn render_policy_has_no_presentation_mode() {
    let policy = CommandOutputRenderPolicy::default();
    assert_eq!(policy.styles.dim_style, b"");
}

#[test]
fn unbounded_admission_does_not_depend_on_retained_state() {
    let runtime = CommandOutputRuntime::default();
    assert_eq!(retained_command_output_bytes(&runtime, 0), 0);
}

#[test]
fn dimmed_rows_frame_physical_lines_independently() {
    let mut output = Vec::new();
    append_dimmed_command_rows(&mut output, styles(), "│ one\n\n│ three\n".as_bytes(), false);
    assert_eq!(
        output,
        b"<dim>\xe2\x94\x82 one<reset>\n<dim><reset>\n<dim>\xe2\x94\x82 three<reset>\n"
    );
}

#[test]
fn compact_and_full_output_style_every_wrapped_row() {
    let text = b"paragraph words\n\n\tvalue";
    let expected = b"<dim>\xe2\x94\x82 paragraph<reset>\n<dim>\xe2\x94\x82 words<reset>\n<dim>\xe2\x94\x82 <reset>\n<dim>\xe2\x94\x82       value<reset>";
    let mut block = CommandOutputBlock {
        total_lines: 1,
        ..CommandOutputBlock::default()
    };
    block.lines.push(CommandOutputLine {
        text: text.to_vec(),
        entry_id: Some(10),
        terminated: true,
        ..CommandOutputLine::default()
    });
    assert_eq!(
        render_compact_command_output(&block, CommandOutputRenderPolicy { styles: styles() }, 16).bytes,
        expected
    );
    let mut expected_full = expected.to_vec();
    expected_full.push(b'\n');
    assert_eq!(render_full_command_output_record(styles(), text, 16), expected_full);
}

#[test]
fn compact_output_caps_physical_rows() {
    let mut block = CommandOutputBlock::default();
    for index in 0..7 {
        block.lines.push(CommandOutputLine {
            text: format!("line-{}", index + 1).into_bytes(),
            entry_id: Some(index + 10),
            terminated: true,
            ..CommandOutputLine::default()
        });
    }
    block.total_lines = block.lines.len();
    let output = render_compact_command_output(&block, CommandOutputRenderPolicy::default(), 40).bytes;
    assert_eq!(hard_line_count(&output), 6);
    assert!(
        output
            .windows("│ line-5".len())
            .any(|value| value == "│ line-5".as_bytes())
    );
    assert!(
        !output
            .windows("│ line-6".len())
            .any(|value| value == "│ line-6".as_bytes())
    );
    assert!(
        output
            .windows("… 2 lines more".len())
            .any(|value| value == "… 2 lines more".as_bytes())
    );
}

#[test]
fn compact_output_stays_bounded_at_one_and_two_columns() {
    let mut block = CommandOutputBlock {
        total_lines: 1,
        ..CommandOutputBlock::default()
    };
    block.lines.push(CommandOutputLine {
        text: b"abcdefghijklmnopqrst".to_vec(),
        entry_id: Some(10),
        ..CommandOutputLine::default()
    });
    for columns in [1, 2] {
        let output = render_compact_command_output(&block, CommandOutputRenderPolicy::default(), columns).bytes;
        assert_eq!(hard_line_count(&output), COMPACT_OUTPUT_ROW_LIMIT + 1);
        for row in output.split(|byte| *byte == b'\n') {
            assert!(visible_width_ignoring_ansi(std::str::from_utf8(row).unwrap()) <= usize::from(columns));
        }
    }
}

#[test]
fn compact_prefix_matches_first_five_full_rows_for_zero_width_runs() {
    let mut text = vec![b'a'];
    for _ in 0..2000 {
        text.extend_from_slice(b"\xcc\x81");
    }
    let mut block = CommandOutputBlock {
        total_lines: 1,
        ..CommandOutputBlock::default()
    };
    block.lines.push(CommandOutputLine {
        text,
        entry_id: Some(10),
        ..CommandOutputLine::default()
    });
    let compact = render_compact_command_output(&block, CommandOutputRenderPolicy::default(), 4).bytes;
    let full = render_full_command_output_record(Styles::default(), &block.lines[0].text, 4);
    assert_eq!(hard_line_count(&compact), 6);
    for (compact_row, full_row) in compact
        .split(|byte| *byte == b'\n')
        .zip(full.split(|byte| *byte == b'\n'))
        .take(COMPACT_OUTPUT_ROW_LIMIT)
    {
        assert_eq!(compact_row, full_row);
    }
    assert_eq!(
        compact.windows(2).filter(|window| *window == b"\xcc\x81").count(),
        COMPACT_OUTPUT_ROW_LIMIT * (crate::assistant_wrap::LITERAL_COMMAND_ZERO_WIDTH_ROW_BYTE_LIMIT / 2)
    );
}

#[test]
fn compact_incomplete_retained_record_shows_one_hidden_line() {
    let mut block = CommandOutputBlock {
        total_lines: 1,
        retention_overflow: true,
        overflow_line_index: Some(0),
        ..CommandOutputBlock::default()
    };
    block.lines.push(CommandOutputLine {
        text: b"retained prefix".to_vec(),
        entry_id: Some(10),
        ..CommandOutputLine::default()
    });
    assert_eq!(
        render_compact_command_output(&block, CommandOutputRenderPolicy::default(), 80).bytes,
        "│ retained prefix\n│ … 1 line more (ctrl+o to view)".as_bytes()
    );
}

#[test]
fn compact_hint_stays_at_final_owned_entry() {
    let mut block = CommandOutputBlock {
        total_lines: 2,
        ..CommandOutputBlock::default()
    };
    block.lines.push(CommandOutputLine {
        text: b"one two three four five six seven eight nine ten".to_vec(),
        entry_id: Some(10),
        ..CommandOutputLine::default()
    });
    block.lines.push(CommandOutputLine {
        text: b"later hidden record".to_vec(),
        record_ordinal: 1,
        entry_id: Some(30),
        ..CommandOutputLine::default()
    });
    let projection = render_compact_command_output(&block, CommandOutputRenderPolicy::default(), 12);
    assert!(
        !projection
            .bytes_for_entry(10)
            .unwrap()
            .windows(6)
            .any(|value| value == b"ctrl+o")
    );
    assert!(
        projection
            .bytes_for_entry(30)
            .unwrap()
            .windows(6)
            .any(|value| value == b"2 more")
    );
}

#[test]
fn process_row_consumes_payload_budget_before_hint() {
    let mut block = CommandOutputBlock {
        total_lines: 6,
        ..CommandOutputBlock::default()
    };
    for index in 0..6 {
        block.lines.push(CommandOutputLine {
            text: format!("line-{}", index + 1).into_bytes(),
            record_ordinal: index,
            entry_id: Some(index as u32 + 1),
            ..CommandOutputLine::default()
        });
    }
    let projection = render_compact_command_output_with_process_presentation(
        &block,
        CommandOutputRenderPolicy::default(),
        80,
        Some(CommandProcessOutcome::Exited { code: 7 }),
    );
    assert_eq!(hard_line_count(&projection.bytes), 6);
    let final_bytes = projection.bytes_for_entry(6).unwrap();
    let status = final_bytes
        .windows(11)
        .position(|value| value == b"exit code 7")
        .unwrap();
    let hint = final_bytes
        .windows(12)
        .position(|value| value == b"2 lines more")
        .unwrap();
    assert!(status < hint);
}

#[test]
fn command_artifact_requires_complete_truncation_metadata() {
    let result = "truncated=true\nstdout_bytes=10\nstderr_bytes=2\noutput_file=/tmp/trogonai-command-1.log";
    assert_eq!(
        command_artifact_handle_from_result(result),
        Some("trogonai-command-1.log")
    );
    assert_eq!(command_artifact_handle_from_result("<stdout>\nx\n</stdout>\n"), None);
}

#[test]
fn decoder_preserves_chunked_utf8_and_stream_order() {
    let mut runtime = CommandOutputRuntime::default();
    write_command_output_chunk(&mut runtime, Styles::default(), Stream::Stdout, b"\xe2\x82", true).unwrap();
    write_command_output_chunk(&mut runtime, Styles::default(), Stream::Stderr, b"err\n", true).unwrap();
    write_command_output_chunk(&mut runtime, Styles::default(), Stream::Stdout, b"\xac\n", true).unwrap();
    flush_command_output_summary(&mut runtime, Styles::default(), true).unwrap();
    let block = &runtime.command_output_blocks[0];
    assert_eq!(block.lines[0].text, "€".as_bytes());
    assert_eq!(block.lines[1].text, b"err");
}

#[test]
fn lifecycle_dirty_entry_id_prefers_the_open_block() {
    let lifecycle_id = ToolLifecycleId::new(
        trogonai_harness_types::TurnId::new(1),
        trogonai_harness_types::ToolCallId::new("run").expect("call id"),
    );
    let mut runtime = CommandOutputRuntime::default();
    runtime.command_output_blocks.push(CommandOutputBlock {
        lifecycle_id: Some(lifecycle_id.clone()),
        entry_id: Some(11),
        ..CommandOutputBlock::default()
    });
    runtime.command_output_blocks.push(CommandOutputBlock {
        lifecycle_id: Some(lifecycle_id.clone()),
        entry_id: Some(22),
        ..CommandOutputBlock::default()
    });
    runtime.command_output_display.open_command_block = Some(1);
    assert_eq!(
        command_output_block_index_for_lifecycle(&runtime, Some(&lifecycle_id)),
        Some(1)
    );
    assert_eq!(
        command_output_dirty_entry_id_for_lifecycle(&runtime, Some(&lifecycle_id)),
        Some(22)
    );
}

#[test]
fn lifecycle_dirty_entry_id_scans_closed_blocks() {
    let lifecycle_id = ToolLifecycleId::new(
        trogonai_harness_types::TurnId::new(2),
        trogonai_harness_types::ToolCallId::new("scan").expect("call id"),
    );
    let mut runtime = CommandOutputRuntime::default();
    runtime.command_output_blocks.push(CommandOutputBlock {
        lifecycle_id: Some(lifecycle_id.clone()),
        entry_id: Some(31),
        ..CommandOutputBlock::default()
    });
    assert_eq!(
        command_output_block_index_for_lifecycle(&runtime, Some(&lifecycle_id)),
        Some(0)
    );
    assert_eq!(
        command_output_dirty_entry_id_for_lifecycle(&runtime, Some(&lifecycle_id)),
        Some(31)
    );
    assert_eq!(command_output_block_index_for_lifecycle(&runtime, None), None);
}
