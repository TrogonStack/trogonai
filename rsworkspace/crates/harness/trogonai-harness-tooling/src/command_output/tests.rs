use super::*;

#[derive(Debug, PartialEq, Eq)]
enum ObservedOperation {
    Text(String),
    Transform(TransformEvent),
    Finish,
    Replace,
}

#[derive(Default)]
struct ObservingSink {
    operations: Vec<ObservedOperation>,
    visible_offset: usize,
    append_calls: usize,
}

impl DecoderSink for ObservingSink {
    fn append_text(&mut self, text: &str) {
        self.append_calls += 1;
        self.visible_offset += text.len();
        if let Some(ObservedOperation::Text(previous)) = self.operations.last_mut() {
            previous.push_str(text);
        } else {
            self.operations.push(ObservedOperation::Text(text.to_owned()));
        }
    }

    fn append_plain_text(&mut self, text: &str) {
        self.append_text(text);
    }

    fn record_transform(&mut self, kind: TransformKind, byte: u8) {
        self.operations.push(ObservedOperation::Transform(TransformEvent {
            visible_offset: self.visible_offset,
            kind,
            byte,
        }));
    }

    fn finish_line(&mut self) {
        self.operations.push(ObservedOperation::Finish);
        self.visible_offset = 0;
    }

    fn replace_line(&mut self) {
        self.operations.push(ObservedOperation::Replace);
        self.visible_offset = 0;
    }
}

fn observe_chunks(chunks: &[&[u8]]) -> Vec<ObservedOperation> {
    let mut decoder = Decoder::default();
    let mut sink = ObservingSink::default();
    for chunk in chunks {
        decoder.append(chunk, &mut sink);
    }
    decoder.finish(&mut sink);
    assert!(decoder.is_idle());
    sink.operations
}

#[test]
fn plain_command_output_is_delivered_without_per_byte_sink_dispatch() {
    let raw: Vec<_> = b"value\t ".iter().copied().cycle().take(64 * 1024).collect();
    let mut decoder = Decoder::default();
    let mut sink = ObservingSink::default();
    decoder.append(&raw, &mut sink);
    decoder.finish(&mut sink);

    assert_eq!(
        sink.operations,
        vec![ObservedOperation::Text(
            String::from_utf8(raw.clone()).expect("ASCII fixture")
        )]
    );
    assert!(decoder.is_idle());
    assert!(
        sink.append_calls <= raw.len() / 1024,
        "plain text incurred {} sink calls for {} bytes",
        sink.append_calls,
        raw.len()
    );
}

#[test]
fn plain_text_hook_fallback_preserves_existing_scalar_callbacks() {
    #[derive(Default)]
    struct UnoptedSink(Vec<String>);
    impl DecoderSink for UnoptedSink {
        fn append_text(&mut self, text: &str) {
            self.0.push(text.to_owned());
        }
        fn finish_line(&mut self) {}
        fn replace_line(&mut self) {}
    }

    let mut decoder = Decoder::default();
    let mut sink = UnoptedSink::default();
    decoder.append(b"plain\t\xe2\x82\xac\0", &mut sink);
    decoder.finish(&mut sink);
    assert_eq!(sink.0, ["p", "l", "a", "i", "n", "\t", "\u{20ac}", "\\x00"]);
    sink.append_plain_text("\u{00b5}");
    assert_eq!(sink.0.last().map(String::as_str), Some("\u{00b5}"));
}

#[test]
fn command_output_operation_history_is_exact_across_every_short_chunk_split() {
    let mut cases = vec![
        b"plain\ttext\nsecond line".to_vec(),
        b"old\rnew\r\nnext\r".to_vec(),
        b"\r\r\n\n\rtext".to_vec(),
        b"utf8:\xc2\xa2\xe2\x82\xac\xf0\x9f\x98\x80 end".to_vec(),
        b"\xe2plain\xc2\x80\xc2\x9f\xc2\xa0\xff\x80".to_vec(),
        b"\xf4\x90\x80\x80\xed\xa0\x80\xc0\xaf\xf0\x9f".to_vec(),
        b"before\0\x01\x07\x7fafter\n".to_vec(),
        b"\x1b[31mred\x1b[0m\tend".to_vec(),
        b"\x1b]title\x07text\x1b]other\x1b\\end".to_vec(),
        b"\x1bXplain\x1b[\xff\x01after".to_vec(),
        b"\x1bnot-an-escape\x1b[31".to_vec(),
        b"\xe2\x1b[0m\rnext\r\n".to_vec(),
    ];
    let mut overflow = b"\x1b]".to_vec();
    overflow.extend_from_slice(&[b'x'; 80]);
    cases.push(overflow);
    for raw in cases {
        let byte_chunks: Vec<_> = raw.chunks(1).collect();
        let expected = observe_chunks(&byte_chunks);
        assert_eq!(observe_chunks(&[&raw]), expected, "raw={raw:?}");
        for first in 0..=raw.len() {
            for second in first..=raw.len() {
                let actual = observe_chunks(&[&raw[..first], &raw[first..second], &raw[second..]]);
                assert_eq!(actual, expected, "raw={raw:?}, splits={first},{second}");
            }
        }
    }
}

#[test]
fn canonical_command_records_preserve_stream_order_and_termination_at_every_split() {
    for raw in [
        b"ascii\tline\rreplacement\r\n\x1b[31mred\x1b[0m".as_slice(),
        b"\xe2\x82\xac\ninvalid\xff\rnew\n",
        b"\x1b]title\x1b\\\xc2\x80end\r",
    ] {
        for split in 0..=raw.len() {
            let mut expected = CanonicalOutput::default();
            for byte in raw[..split].chunks(1) {
                expected.append(Stream::Stdout, byte);
            }
            expected.append(Stream::Stderr, b"error\n");
            for byte in raw[split..].chunks(1) {
                expected.append(Stream::Stdout, byte);
            }
            expected.finish();
            let mut actual = CanonicalOutput::default();
            actual.append(Stream::Stdout, &raw[..split]);
            actual.append(Stream::Stderr, b"error\n");
            actual.append(Stream::Stdout, &raw[split..]);
            actual.finish();

            assert_canonical_equal(&expected, &actual);
            for (left, right) in expected.records().iter().zip(actual.records()) {
                assert_eq!(left.terminated, right.terminated);
            }
        }
    }
}

fn normalize_for_test(chunks: &[&[u8]]) -> CanonicalOutput {
    let mut output = CanonicalOutput::default();
    for chunk in chunks {
        output.append(Stream::Stdout, chunk);
    }
    output.finish();
    output
}

fn assert_canonical_equal(expected: &CanonicalOutput, actual: &CanonicalOutput) {
    assert_eq!(expected.records().len(), actual.records().len());
    for (left, right) in expected.records().iter().zip(actual.records()) {
        assert_eq!(left.stream, right.stream);
        assert_eq!(left.text, right.text);
        assert_eq!(left.transforms, right.transforms);
    }
}

#[test]
fn command_output_normalization_is_chunk_independent() {
    let input: &[u8] =
        b"progress 1\rprogress 2\rDONE\n\n\x1b[31mred\x1b[0m\tutf8:\xe2\x82\xac invalid:\xff literal:\\x0d";

    let expected = normalize_for_test(&[input]);

    for split in 0..=input.len() {
        let actual = normalize_for_test(&[&input[..split], &input[split..]]);
        assert_canonical_equal(&expected, &actual);
    }

    assert_eq!(expected.records().len(), 3);
    assert_eq!(expected.records()[0].text, "DONE");
    assert_eq!(expected.records()[1].text, "");
    assert_eq!(
        expected.records()[2].text,
        "red\tutf8:\u{20ac} invalid:\\xff literal:\\x0d"
    );
}

#[test]
fn canonical_output_keeps_first_record_stream_order_across_callbacks() {
    let mut output = CanonicalOutput::default();
    output.append(Stream::Stdout, b"A");
    output.append(Stream::Stderr, b"B\n");
    output.append(Stream::Stdout, b"\n");
    output.finish();

    assert_eq!(output.records().len(), 2);
    assert_eq!(output.records()[0].stream, Stream::Stdout);
    assert_eq!(output.records()[0].text, "A");
    assert_eq!(output.records()[1].stream, Stream::Stderr);
    assert_eq!(output.records()[1].text, "B");
}

#[test]
fn pending_decoder_bytes_reserve_cross_stream_record_order() {
    let cases: [(&[u8], &[u8], &str); 2] = [(b"\xe2", b"\x82\xac\n", "\u{20ac}"), (b"\x1b[", b"31mred\n", "red")];
    for (head, tail, visible) in cases {
        let mut output = CanonicalOutput::default();
        output.append(Stream::Stdout, head);
        output.append(Stream::Stderr, b"err\n");
        output.append(Stream::Stdout, tail);
        output.finish();

        assert_eq!(output.records().len(), 2);
        assert_eq!(output.records()[0].stream, Stream::Stdout);
        assert_eq!(output.records()[0].text, visible);
        assert_eq!(output.records()[1].stream, Stream::Stderr);
        assert_eq!(output.records()[1].text, "err");
    }
}

#[test]
fn unterminated_ansi_only_callback_does_not_create_a_blank_record() {
    let mut output = CanonicalOutput::default();
    output.append(Stream::Stdout, b"\x1b[31m");
    output.finish();
    assert!(output.records().is_empty());
}

#[test]
fn foreground_result_extraction_is_exact_and_rejects_delimiter_collisions() {
    let mut live = CanonicalOutput::default();
    live.append(Stream::Stdout, b"one\n");
    live.finish();

    let extracted =
        canonicalize_foreground_result("exit_code=0\n<stdout>\none\n</stdout>\n").expect("a well-formed envelope");
    assert_eq!(live, extracted);

    let whitespace =
        canonicalize_foreground_result("exit_code=0\n<stdout>\n one \n</stdout>\n").expect("a well-formed envelope");
    assert_ne!(live, whitespace);

    assert!(canonicalize_foreground_result("exit_code=0\n<stdout>\nliteral\n</stdout>\ntail\n</stdout>\n").is_none());
    assert!(canonicalize_foreground_result("timeout=true\ncommand timed out and was terminated\n").is_none());
}

#[test]
fn canonical_equality_distinguishes_transforms_from_literal_projections() {
    let cases: [(&[u8], &[u8]); 5] = [
        (b"\x00\n", b"\\x00\n"),
        (b"\xff\n", b"\\xff\n"),
        (b"\xc2\x80\n", b"\\u{0080}\n"),
        (b"\x1b[31mred\x1b[0m\n", b"red\n"),
        (b"old\rnew\n", b"new\n"),
    ];
    for (raw_bytes, projected_bytes) in cases {
        let mut raw = CanonicalOutput::default();
        raw.append(Stream::Stdout, raw_bytes);
        raw.finish();

        let mut preserved = CanonicalOutput::default();
        preserved.append(Stream::Stdout, raw_bytes);
        preserved.finish();
        assert_eq!(raw, preserved);

        let mut projected = CanonicalOutput::default();
        projected.append(Stream::Stdout, projected_bytes);
        projected.finish();
        assert_ne!(raw, projected);
    }

    let mut literal_live = CanonicalOutput::default();
    literal_live.append(Stream::Stdout, b"\\x00\n");
    literal_live.finish();
    let mut literal_result = CanonicalOutput::default();
    literal_result.append(Stream::Stdout, b"\\x00");
    literal_result.finish();
    assert_eq!(literal_live, literal_result);
}

#[test]
fn an_aborted_escape_never_leaks_a_raw_high_byte_into_visible_text() {
    let mut output = CanonicalOutput::default();
    output.append(Stream::Stdout, b"\x1b[\xff\x01");
    output.finish();

    assert_eq!(output.records().len(), 1);
    assert_eq!(output.records()[0].text, "\\x1b[\\xff\\x01");
}

#[test]
fn the_envelope_allowance_covers_every_delimiter_it_names() {
    assert_eq!(MAX_FOREGROUND_RESULT_ENVELOPE_BYTES, 71);
}

#[test]
fn a_status_line_is_only_valid_when_the_grammar_defines_it() {
    assert!(valid_foreground_status("process finished"));
    assert!(valid_foreground_status("exit_code=0"));
    assert!(valid_foreground_status("exit_code=-1"));
    assert!(valid_foreground_status("signal=9"));
    assert!(!valid_foreground_status("exit_code=abc"));
    assert!(!valid_foreground_status("timeout=true"));
    assert!(!valid_foreground_status(""));
}

#[test]
fn a_decoder_is_idle_only_when_no_byte_is_held_back() {
    struct Discard;
    impl DecoderSink for Discard {
        fn append_text(&mut self, _text: &str) {}
        fn finish_line(&mut self) {}
        fn replace_line(&mut self) {}
    }

    let mut decoder = Decoder::default();
    assert!(decoder.is_idle());
    decoder.append(b"\xe2", &mut Discard);
    assert!(!decoder.is_idle());
    decoder.append(b"\x82\xac", &mut Discard);
    assert!(decoder.is_idle());
    decoder.append(b"\r", &mut Discard);
    assert!(!decoder.is_idle());
    decoder.finish(&mut Discard);
    assert!(decoder.is_idle());
}
