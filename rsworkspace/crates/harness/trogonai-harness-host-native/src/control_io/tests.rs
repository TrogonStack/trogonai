use rustix::pipe::pipe;

use super::{
    CONTROL_FRAME_LEN, InvalidControlFrameError, ReadOutputChunkError, decode_control_frame, read_control_frame,
    read_output_chunk,
};
use crate::pty::write_all_fd;

fn frame_bytes(kind: u8, value: u32) -> [u8; CONTROL_FRAME_LEN] {
    let mut bytes = [0u8; CONTROL_FRAME_LEN];
    bytes[0] = kind;
    bytes[1..5].copy_from_slice(&value.to_le_bytes());
    bytes
}

#[test]
fn decode_control_frame_reads_a_little_endian_value_for_every_valid_kind() {
    for kind in 1..=7u8 {
        let frame = decode_control_frame(frame_bytes(kind, 0x0102_0304)).unwrap();
        assert_eq!(kind, frame.kind);
        assert_eq!(0x0102_0304, frame.value);
    }
}

#[test]
fn decode_control_frame_rejects_a_kind_byte_outside_one_to_seven() {
    for kind in [0u8, 8, 255] {
        assert_eq!(
            InvalidControlFrameError(kind),
            decode_control_frame(frame_bytes(kind, 0)).unwrap_err()
        );
    }
}

#[test]
fn read_control_frame_decodes_exactly_five_bytes_off_the_descriptor() {
    let (read_end, write_end) = pipe().unwrap();
    write_all_fd(&write_end, &frame_bytes(3, 42), false).unwrap();

    let frame = read_control_frame(&read_end).unwrap();

    assert_eq!(3, frame.kind);
    assert_eq!(42, frame.value);
}

#[test]
fn read_control_frame_reports_end_of_stream_when_the_writer_closes_early() {
    let (read_end, write_end) = pipe().unwrap();
    write_all_fd(&write_end, &[1, 2, 3], false).unwrap();
    drop(write_end);

    assert!(read_control_frame(&read_end).is_err());
}

#[test]
fn read_output_chunk_reads_what_is_already_available_without_filling_the_buffer() {
    let (read_end, write_end) = pipe().unwrap();
    write_all_fd(&write_end, b"hello", false).unwrap();

    let mut buffer = [0u8; 16];
    let count = read_output_chunk(&read_end, &mut buffer, 50).unwrap();

    assert_eq!(b"hello", &buffer[..count]);
}

#[test]
fn read_output_chunk_reports_no_bytes_once_the_timeout_elapses_with_nothing_written() {
    let (read_end, _write_end) = pipe().unwrap();

    let mut buffer = [0u8; 16];
    let count = read_output_chunk(&read_end, &mut buffer, 10).unwrap();

    assert_eq!(0, count);
}

#[test]
fn read_output_chunk_reads_what_a_closed_writer_left_behind() {
    let (read_end, write_end) = pipe().unwrap();
    write_all_fd(&write_end, b"tail", false).unwrap();
    drop(write_end);

    let mut buffer = [0u8; 16];
    let count = read_output_chunk(&read_end, &mut buffer, 50).unwrap();

    assert_eq!(b"tail", &buffer[..count]);
}

#[test]
fn read_output_chunk_reports_end_of_stream_once_the_writer_closes_before_any_byte() {
    let (read_end, write_end) = pipe().unwrap();
    drop(write_end);

    let mut buffer = [0u8; 16];
    assert!(matches!(
        read_output_chunk(&read_end, &mut buffer, 50),
        Err(ReadOutputChunkError::EndOfStream)
    ));
}
