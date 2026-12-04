use super::*;
#[test]
fn oversized_and_unknown_frames_are_rejected_before_allocating_payloads() {
    let mut bytes = vec![2, 0, 0, 0, 1];
    bytes.extend_from_slice(&u32::MAX.to_be_bytes());
    assert!(read(&mut bytes.as_slice()).is_err());
    assert!(read(&mut [8, 0, 0, 0, 1, 0, 0, 0, 0].as_slice()).is_err());
}
#[test]
fn multiplexed_connection_ids_and_close_frames_roundtrip() {
    let frames = [
        Frame::Ready,
        Frame::Open(1),
        Frame::Open(2),
        Frame::Data(2, b"two".to_vec()),
        Frame::Close(1),
    ];
    let mut encoded = Vec::new();
    for frame in &frames {
        write(&mut encoded, frame).expect("encode");
    }
    let mut encoded = encoded.as_slice();
    for frame in frames {
        assert_eq!(read(&mut encoded).expect("decode"), frame);
    }
}
