use super::*;

fn recorded(header: &TapeHeader<'_>, frames: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = header.encode();
    for frame in frames {
        bytes.extend_from_slice(frame);
    }
    bytes
}

fn frames_of(bytes: &[u8]) -> Vec<Frame<'_>> {
    Tape::read(bytes)
        .expect("the recording is readable")
        .frames()
        .map(|frame| frame.expect("the frame is whole"))
        .collect()
}

#[test]
fn a_recording_says_how_big_the_terminal_was_when_it_started() {
    let bytes = TapeHeader::new(120, 40, 1_700_000_000_000, "1.2.3").encode();

    let tape = Tape::read(&bytes).expect("the recording is readable");

    assert_eq!(tape.header().cols, 120);
    assert_eq!(tape.header().rows, 40);
    assert_eq!(tape.header().epoch_ms, 1_700_000_000_000);
    assert_eq!(tape.header().version, "1.2.3");
    assert_eq!(tape.frames().count(), 0);
}

#[test]
fn a_recording_written_frame_by_frame_reads_back_frame_by_frame() {
    let mut recorder = TapeRecorder::started(1_000);
    let written = vec![
        recorder.stdout(1_010, b"hello\n").expect("output is recorded"),
        recorder.resize(1_020, 60, 20),
        recorder.sigint(1_030),
        recorder.marker(1_040, ""),
        recorder.marker(1_050, "after-resize"),
        recorder.stdout(1_060, b"world").expect("output is recorded"),
    ];
    let bytes = recorded(&TapeHeader::new(80, 24, 1_000, "vtest"), &written);

    let frames = frames_of(&bytes);

    let kinds: Vec<Kind> = frames.iter().map(|frame| frame.kind).collect();
    assert_eq!(
        kinds,
        vec![
            Kind::Stdout,
            Kind::Resize,
            Kind::Sigint,
            Kind::Marker,
            Kind::Marker,
            Kind::Stdout
        ]
    );
    assert_eq!(frames[0].payload, b"hello\n");
    assert_eq!(frames[1].terminal_size(), Some((60, 20)));
    assert_eq!(frames[2].payload, b"");
    assert_eq!(frames[3].payload, b"");
    assert_eq!(frames[4].payload, b"after-resize");
    assert_eq!(frames[5].payload, b"world");
}

#[test]
fn a_file_that_is_not_a_recording_is_refused_before_its_bytes_are_believed() {
    let mut bytes = b"NOTA\x01".to_vec();
    bytes.extend_from_slice(&[0; 32]);

    assert_eq!(Tape::read(&bytes), Err(TapeError::BadMagic));
}

#[test]
fn a_recording_cut_short_of_its_header_is_refused() {
    assert_eq!(Tape::read(&MAGIC), Err(TapeError::TooShort));
}

#[test]
fn a_header_that_promises_more_version_than_it_has_is_refused() {
    let mut bytes = TapeHeader::new(80, 24, 123, "ab").encode();
    bytes[FIXED_HEADER_BYTES - 1] = 3;

    assert_eq!(Tape::read(&bytes), Err(TapeError::TruncatedVersion));
}

#[test]
fn a_version_too_long_to_declare_is_cut_where_a_character_ends() {
    let version = "é".repeat(128);
    let header = TapeHeader::new(80, 24, 123, &version);
    let bytes = recorded(&header, &[TapeRecorder::started(0).sigint(0)]);

    let tape = Tape::read(&bytes).expect("the recording is readable");

    assert_eq!(header.declared_version(), "é".repeat(127));
    assert_eq!(bytes[FIXED_HEADER_BYTES - 1], 254);
    assert_eq!(tape.header().version, "é".repeat(127));
    assert_eq!(frames_of(&bytes).len(), 1);
}

#[test]
fn a_version_that_is_not_text_is_refused_rather_than_shown() {
    let mut bytes = TapeHeader::new(80, 24, 123, "").encode();
    bytes[FIXED_HEADER_BYTES - 1] = 1;
    bytes.push(0xff);

    assert_eq!(Tape::read(&bytes), Err(TapeError::VersionNotText));
}

#[test]
fn a_tape_ending_in_a_part_of_a_frame_header_reports_where_it_stopped() {
    let mut bytes = TapeHeader::new(80, 24, 123, "").encode();
    bytes.extend_from_slice(&[1, 2, 3]);

    let read: Vec<_> = Tape::read(&bytes)
        .expect("the recording is readable")
        .frames()
        .collect();

    assert_eq!(read, vec![Err(TapeError::TruncatedFrameHeader)]);
}

#[test]
fn a_frame_that_promises_more_payload_than_the_tape_holds_is_refused() {
    let mut bytes = TapeHeader::new(80, 24, 123, "").encode();
    bytes.extend_from_slice(&0_i32.to_le_bytes());
    bytes.push(Kind::Stdout.as_byte());
    bytes.extend_from_slice(&5_u32.to_le_bytes());
    bytes.extend_from_slice(b"ab");

    let read: Vec<_> = Tape::read(&bytes)
        .expect("the recording is readable")
        .frames()
        .collect();

    assert_eq!(read, vec![Err(TapeError::TruncatedFramePayload)]);
}

#[test]
fn a_frame_after_an_unreadable_one_is_not_offered_as_wreckage() {
    let mut bytes = TapeHeader::new(80, 24, 123, "").encode();
    bytes.extend_from_slice(&0_i32.to_le_bytes());
    bytes.push(Kind::Stdout.as_byte());
    bytes.extend_from_slice(&u32::MAX.to_le_bytes());
    bytes.extend_from_slice(&TapeRecorder::started(0).sigint(0));

    let read: Vec<_> = Tape::read(&bytes)
        .expect("the recording is readable")
        .frames()
        .collect();

    assert_eq!(read, vec![Err(TapeError::TruncatedFramePayload)]);
}

#[test]
fn a_kind_this_build_does_not_know_is_carried_rather_than_dropped() {
    let unknown = Frame {
        delta_ms: 7,
        kind: Kind::from_byte(200),
        payload: b"x",
    };
    let bytes = recorded(&TapeHeader::new(80, 24, 123, ""), &[unknown.encode()]);

    let frames = frames_of(&bytes);

    assert_eq!(frames, vec![unknown]);
    assert_eq!(frames[0].kind.as_byte(), 200);
}

#[test]
fn a_resize_frame_whose_payload_is_the_wrong_size_is_not_a_size() {
    let malformed = Frame {
        delta_ms: 0,
        kind: Kind::Resize,
        payload: b"x",
    };
    let bytes = recorded(&TapeHeader::new(80, 24, 123, ""), &[malformed.encode()]);

    let frames = frames_of(&bytes);

    assert_eq!(frames[0].kind, Kind::Resize);
    assert_eq!(frames[0].payload, b"x");
    assert_eq!(frames[0].terminal_size(), None);
}

#[test]
fn nothing_printed_is_not_worth_a_frame() {
    let mut recorder = TapeRecorder::started(0).including_stdin();

    assert_eq!(recorder.stdout(10, b""), None);
    assert_eq!(recorder.stdin(10, b""), None);
}

#[test]
fn what_the_person_types_is_recorded_only_when_they_asked_for_it() {
    let mut silent = TapeRecorder::started(0);
    let mut listening = TapeRecorder::started(0).including_stdin();

    assert_eq!(silent.stdin(10, b"secret"), None);
    assert!(listening.stdin(10, b"secret").is_some());
}

#[test]
fn frames_are_timed_from_the_previous_frame_rather_than_the_start() {
    let mut recorder = TapeRecorder::started(1_000);
    let written = vec![recorder.sigint(1_250), recorder.sigint(1_300), recorder.sigint(2_300)];
    let bytes = recorded(&TapeHeader::new(80, 24, 1_000, ""), &written);

    let deltas: Vec<i32> = frames_of(&bytes).iter().map(|frame| frame.delta_ms).collect();

    assert_eq!(deltas, vec![250, 50, 1_000]);
}

#[test]
fn a_clock_that_went_backwards_does_not_move_a_recording_backwards() {
    let mut recorder = TapeRecorder::started(5_000);
    let bytes = recorded(
        &TapeHeader::new(80, 24, 5_000, ""),
        &[recorder.sigint(4_000), recorder.sigint(4_500)],
    );

    let deltas: Vec<i32> = frames_of(&bytes).iter().map(|frame| frame.delta_ms).collect();

    assert_eq!(deltas, vec![0, 500]);
}

#[test]
fn a_gap_longer_than_a_delta_can_hold_is_kept_at_the_longest_it_can_hold() {
    let mut recorder = TapeRecorder::started(0);
    let bytes = recorded(&TapeHeader::new(80, 24, 0, ""), &[recorder.sigint(i64::MAX)]);

    assert_eq!(frames_of(&bytes)[0].delta_ms, i32::MAX);
}

#[test]
fn the_kinds_a_tape_names_survive_the_round_trip() {
    for byte in 0..=u8::MAX {
        assert_eq!(Kind::from_byte(byte).as_byte(), byte);
    }
    assert_eq!(Kind::from_byte(1), Kind::Stdout);
    assert_eq!(Kind::from_byte(5), Kind::Marker);
    assert_eq!(Kind::from_byte(0), Kind::Unrecognized(0));
}

#[test]
fn input_capture_is_off_unless_the_value_says_otherwise() {
    for asked in [" 1 ", "true", "TRUE", "On", "\ton\n"] {
        assert!(stdin_capture_requested(asked), "{asked:?} asks for capture");
    }
    for quiet in ["", "0", "false", "off", "yes", "1 1"] {
        assert!(!stdin_capture_requested(quiet), "{quiet:?} does not ask for capture");
    }
}

#[test]
fn the_startup_policy_is_decided_before_anything_is_opened() {
    let cases: &[(TapeStartupInput<'_>, TapeStartupPolicy)] = &[
        (
            TapeStartupInput::default(),
            TapeStartupPolicy {
                destination: TapeStartupDestination::Inactive,
                record_stdin: false,
                strict_start: false,
                show_inline_notice: false,
            },
        ),
        (
            TapeStartupInput {
                debug_record: Some("1"),
                ..TapeStartupInput::default()
            },
            TapeStartupPolicy {
                destination: TapeStartupDestination::Automatic,
                record_stdin: false,
                strict_start: true,
                show_inline_notice: true,
            },
        ),
        (
            TapeStartupInput {
                debug_record: Some("0"),
                record_input: Some("1"),
                ..TapeStartupInput::default()
            },
            TapeStartupPolicy {
                destination: TapeStartupDestination::Inactive,
                record_stdin: false,
                strict_start: false,
                show_inline_notice: false,
            },
        ),
        (
            TapeStartupInput {
                configured_path: Some(" /tmp/recording.trogonaitape "),
                record_input: Some("true"),
                silent_banner: Some("yes"),
                ..TapeStartupInput::default()
            },
            TapeStartupPolicy {
                destination: TapeStartupDestination::Explicit(PathBuf::from("/tmp/recording.trogonaitape")),
                record_stdin: true,
                strict_start: false,
                show_inline_notice: false,
            },
        ),
        (
            TapeStartupInput {
                debug_record: Some("ON"),
                configured_path: Some("/tmp/explicit.trogonaitape"),
                silent_banner: Some("false"),
                ..TapeStartupInput::default()
            },
            TapeStartupPolicy {
                destination: TapeStartupDestination::Explicit(PathBuf::from("/tmp/explicit.trogonaitape")),
                record_stdin: false,
                strict_start: true,
                show_inline_notice: true,
            },
        ),
    ];

    for (input, expected) in cases {
        assert_eq!(tape_startup_policy(*input), *expected);
    }
}

#[test]
fn debug_recording_accepts_the_same_words_the_contract_does() {
    for asked in ["1", "TRUE", "yes", "On"] {
        assert!(debug_recording_requested(asked), "{asked:?} turns recording on");
    }
    assert!(!debug_recording_requested("0"));
}

#[test]
fn a_file_the_person_named_is_the_file_that_is_written() {
    let request = tape_request(Some("/tmp/session.trogonaitape"), false);

    assert_eq!(
        request,
        TapeRequest::Named {
            destination: TapeDestination {
                path: PathBuf::from("/tmp/session.trogonaitape"),
                creation: TapeCreation::Replace,
            },
            required: false,
        }
    );
}

#[test]
fn a_recording_the_person_asked_for_on_the_command_line_is_owed_its_failure() {
    let TapeRequest::Named { required, .. } = tape_request(Some("/tmp/a.trogonaitape"), true) else {
        panic!("a named path is a named request");
    };

    assert!(required, "the person asked for this one themselves");
}

#[test]
fn a_variable_holding_only_spaces_is_a_variable_nobody_set() {
    assert_eq!(tape_request(Some("  \t\r\n "), false), TapeRequest::Declined);
    assert_eq!(tape_request(Some(""), true), TapeRequest::Automatic);
    assert_eq!(tape_request(None, false), TapeRequest::Declined);
}

#[test]
fn asking_to_record_without_naming_a_file_leaves_the_naming_to_trogonai() {
    assert_eq!(tape_request(None, true), TapeRequest::Automatic);
}

#[test]
fn a_named_path_is_kept_with_the_spaces_around_it_removed() {
    let TapeRequest::Named { destination, .. } = tape_request(Some("  /tmp/a.trogonaitape\n"), false) else {
        panic!("a named path is a named request");
    };

    assert_eq!(destination.path, PathBuf::from("/tmp/a.trogonaitape"));
}

#[test]
fn tapes_trogonai_names_itself_live_with_the_rest_of_a_persons_trogonai_state() {
    assert_eq!(
        automatic_tape_root(Some("/home/ada"), Some("/scratch")),
        PathBuf::from("/home/ada/.trogonai-agent/recordings")
    );
}

#[test]
fn without_a_home_a_tape_goes_where_nobody_will_come_looking_for_it() {
    assert_eq!(
        automatic_tape_root(None, Some("/scratch")),
        PathBuf::from("/scratch/trogonai-recordings")
    );
    assert_eq!(
        automatic_tape_root(Some("   "), None),
        PathBuf::from("/tmp/trogonai-recordings")
    );
}

#[test]
fn a_name_trogonai_invents_orders_by_moment_and_separates_by_chance() {
    let name = automatic_tape_name(1_700_000_000_123, [0x0a, 0xff, 0x00, 0x10, 0x9c, 0x7d]);

    assert_eq!(name, "trogonai-record-1700000000123-0aff00109c7d.trogonaitape");
}

#[test]
fn two_sessions_starting_in_the_same_millisecond_do_not_share_a_name() {
    let moment = 1_700_000_000_123;

    assert_ne!(
        automatic_tape_name(moment, [1, 2, 3, 4, 5, 6]),
        automatic_tape_name(moment, [1, 2, 3, 4, 5, 7])
    );
}

#[test]
fn a_tape_trogonai_named_itself_is_not_allowed_to_land_on_another_one() {
    let destination = automatic_tape_destination(Path::new("/home/ada/.trogonai-agent/recordings"), 7, [0; 6]);

    assert_eq!(
        destination.path,
        PathBuf::from("/home/ada/.trogonai-agent/recordings/trogonai-record-7-000000000000.trogonaitape")
    );
    assert_eq!(destination.creation, TapeCreation::Fresh);
}

#[test]
fn a_transcript_of_a_session_is_not_for_the_rest_of_the_machine_to_read() {
    assert_eq!(TapeCreation::Fresh.mode(), Some(Mode::PRIVATE_FILE));
    assert_eq!(TapeCreation::Replace.mode(), None);
}
