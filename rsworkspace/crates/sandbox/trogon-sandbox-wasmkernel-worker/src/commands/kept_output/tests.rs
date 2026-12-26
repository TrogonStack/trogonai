use super::*;

fn kept(stream: OutputStream, retention: OutputRetention, max: usize, parts: &[&[u8]]) -> (Vec<u8>, OutputTruncation) {
    let mut kept = KeptOutput::new(stream, retention, max);
    for part in parts {
        kept.push(part);
    }
    kept.finish()
}

#[test]
fn a_buffered_stream_keeps_both_its_ends() {
    let (bytes, truncated) = kept(
        OutputStream::Stdout,
        OutputRetention::Buffer,
        8,
        &[b"head", b"middle", b"tail"],
    );
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.starts_with("head") && text.ends_with("tail") && !text.contains("middle"),
        "{text}"
    );
    assert_eq!(truncated, OutputTruncation::Truncated);
}

#[test]
fn a_stream_only_command_keeps_the_end_of_stderr_alone() {
    let max = OutputRetention::STREAM_ONLY_STDERR_TAIL_BYTES;
    let long = [vec![b'a'; max], b"end".to_vec()];
    let long: Vec<&[u8]> = long.iter().map(Vec::as_slice).collect();
    let (stderr, truncated) = kept(OutputStream::Stderr, OutputRetention::StreamOnly, 8, &long);
    assert!(stderr.len() == max && stderr.ends_with(b"aend"), "{}", stderr.len());
    assert_eq!(truncated, OutputTruncation::Complete);
    let (stdout, _) = kept(OutputStream::Stdout, OutputRetention::StreamOnly, 8, &long);
    assert!(stdout.is_empty());
}
