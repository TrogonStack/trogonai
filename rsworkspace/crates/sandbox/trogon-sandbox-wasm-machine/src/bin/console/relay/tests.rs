use super::*;
use tokio::sync::mpsc;

struct Guest {
    room: Option<usize>,
    packets: Vec<Vec<u8>>,
}

impl GuestFrames for Guest {
    fn room(&mut self, _id: u32) -> Result<Option<usize>, RelayError> {
        Ok(self.room)
    }

    fn deliver(&mut self, packet: &[u8]) -> Result<(), RelayError> {
        self.packets.push(packet.to_vec());
        Ok(())
    }
}

type RelayFixture = (Relay, mpsc::Receiver<Vec<u8>>, mpsc::Sender<Vec<u8>>);

fn fixture(credits: u32) -> Result<RelayFixture, RelayError> {
    let (socket, outgoing, incoming) = transport::Transport::fixture();
    Ok((
        Relay {
            socket,
            grants: ["fixture.test:8080".parse()?].into_iter().collect(),
            streams: BTreeMap::new(),
            next_remote: Some(1),
            initial_credit: credits,
        },
        outgoing,
        incoming,
    ))
}

fn connect(id: u32, host: &str, port: u16) -> Vec<u8> {
    let mut destination = vec![1];
    destination.extend_from_slice(&port.to_le_bytes());
    destination.extend_from_slice(host.as_bytes());
    frame(CONNECT, id, &destination)
}

#[test]
fn destination_grants_are_exact_host_and_nonzero_port_pairs() -> Result<(), RelayError> {
    assert_eq!(
        "Fixture.TEST:8080".parse::<Destination>()?,
        "fixture.test:8080".parse()?
    );
    for value in [
        "fixture.test",
        "fixture.test:",
        "fixture.test:0",
        "fixture.test:65536",
        "fixture.test:+80",
        "*.test:80",
        "fixture.test/path:80",
        "[::1]:80",
        "fixture.test:80\n",
    ] {
        assert!(value.parse::<Destination>().is_err(), "{value}");
    }
    let (mut relay, mut outgoing, _incoming) = fixture(1)?;
    for packet in [
        connect(7, "fixture.test", 8081),
        connect(7, "198.18.0.1", 8080),
        connect(7, "other.test", 8080),
    ] {
        assert_eq!(relay.guest(&packet)?, Some(frame(CLOSE, 7, &[REFUSED])));
    }
    assert!(!relay.busy());
    assert!(matches!(outgoing.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    relay.grants.clear();
    assert_eq!(
        relay.guest(&connect(8, "fixture.test", 8080))?,
        Some(frame(CLOSE, 8, &[REFUSED]))
    );
    assert!(!relay.busy());
    assert!(matches!(outgoing.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    Ok(())
}

#[test]
fn guest_cannot_send_past_relay_credit() -> Result<(), RelayError> {
    let (mut relay, mut outgoing, _incoming) = fixture(1)?;
    assert_eq!(
        relay.guest(&connect(7, "fixture.test", 8080))?,
        Some(frame(CONTINUE, 7, &1_u32.to_le_bytes()))
    );
    assert_eq!(relay.guest(&frame(DATA, 7, b"first"))?, None);
    assert_eq!(
        relay.guest(&frame(DATA, 7, b"overflow"))?,
        Some(frame(CLOSE, 7, &[OVERFLOW]))
    );
    assert!(!relay.busy());
    assert_eq!(outgoing.try_recv().ok(), Some(connect(1, "fixture.test", 8080)));
    assert_eq!(outgoing.try_recv().ok(), Some(frame(DATA, 1, b"first")));
    assert_eq!(outgoing.try_recv().ok(), Some(frame(CLOSE, 1, &[OVERFLOW])));
    Ok(())
}

#[test]
fn advertised_credit_burst_survives_a_busy_transport() -> Result<(), RelayError> {
    let (mut relay, mut outgoing, _incoming) = fixture(MAX_CREDIT)?;
    relay.guest(&connect(7, "fixture.test", 8080))?;
    let mut sent = Vec::new();
    for sequence in 0..MAX_CREDIT {
        if !relay.ready() {
            while let Ok(packet) = outgoing.try_recv() {
                sent.push(packet);
            }
        }
        assert!(relay.ready());
        assert_eq!(
            relay.guest(&frame(DATA, 7, &sequence.to_le_bytes()))?,
            None,
            "refused advertised packet {sequence}"
        );
    }
    while let Ok(packet) = outgoing.try_recv() {
        sent.push(packet);
    }
    let expected: Vec<_> = std::iter::once(connect(1, "fixture.test", 8080))
        .chain((0..MAX_CREDIT).map(|sequence| frame(DATA, 1, &sequence.to_le_bytes())))
        .collect();
    assert_eq!(sent, expected);
    assert!(relay.busy());
    Ok(())
}

#[test]
fn reused_guest_id_never_receives_the_previous_remote_stream() -> Result<(), RelayError> {
    let (mut relay, mut outgoing, _incoming) = fixture(2)?;
    relay.guest(&connect(7, "fixture.test", 8080))?;
    relay.guest(&frame(CLOSE, 7, &[2]))?;
    relay.guest(&connect(7, "fixture.test", 8080))?;
    assert_eq!(outgoing.try_recv().ok(), Some(connect(1, "fixture.test", 8080)));
    assert_eq!(outgoing.try_recv().ok(), Some(frame(CLOSE, 1, &[2])));
    assert_eq!(outgoing.try_recv().ok(), Some(connect(2, "fixture.test", 8080)));
    relay.remote(&frame(DATA, 1, b"stale"))?;
    relay.remote(&frame(CLOSE, 1, &[2]))?;
    relay.remote(&frame(DATA, 2, b"current"))?;
    let mut guest = Guest {
        room: Some(1024),
        packets: Vec::new(),
    };
    relay.poll_guest(&mut guest)?;
    assert_eq!(guest.packets, [frame(DATA, 7, b"current")]);
    assert!(relay.busy());
    Ok(())
}

#[test]
fn incoming_stream_overflow_is_bounded_and_closes_the_stream() -> Result<(), RelayError> {
    let (mut relay, mut outgoing, _incoming) = fixture(2)?;
    relay.guest(&connect(7, "fixture.test", 8080))?;
    let chunk = vec![b'x'; MAX_FRAME - 5];
    for _ in 0..STREAM_WINDOW / chunk.len() {
        relay.remote(&frame(DATA, 1, &chunk))?;
    }
    let remaining = STREAM_WINDOW - relay.streams[&7].buffered.len();
    relay.remote(&frame(DATA, 1, &vec![b'y'; remaining]))?;
    relay.remote(&frame(DATA, 1, b"overflow"))?;
    assert_eq!(relay.streams[&7].buffered.len(), 0);
    let mut guest = Guest {
        room: Some(1024),
        packets: Vec::new(),
    };
    relay.poll_guest(&mut guest)?;
    assert_eq!(guest.packets, [frame(CLOSE, 7, &[OVERFLOW])]);
    assert!(!relay.busy());
    assert_eq!(outgoing.try_recv().ok(), Some(connect(1, "fixture.test", 8080)));
    assert_eq!(outgoing.try_recv().ok(), Some(frame(CLOSE, 1, &[OVERFLOW])));
    Ok(())
}

#[test]
fn remote_close_waits_for_buffered_data_and_guest_capacity() -> Result<(), RelayError> {
    let (mut relay, _outgoing, _incoming) = fixture(2)?;
    relay.guest(&connect(7, "fixture.test", 8080))?;
    relay.remote(&frame(DATA, 1, b"response"))?;
    relay.remote(&frame(CLOSE, 1, &[2]))?;
    let mut guest = Guest {
        room: Some(0),
        packets: Vec::new(),
    };
    relay.poll_guest(&mut guest)?;
    assert!(guest.packets.is_empty());
    assert!(relay.busy());
    guest.room = Some(4);
    relay.poll_guest(&mut guest)?;
    assert_eq!(guest.packets, [frame(DATA, 7, b"resp")]);
    guest.room = Some(1024);
    relay.poll_guest(&mut guest)?;
    assert_eq!(
        guest.packets,
        [frame(DATA, 7, b"resp"), frame(DATA, 7, b"onse"), frame(CLOSE, 7, &[2])]
    );
    assert!(!relay.busy());
    Ok(())
}

#[test]
fn transport_disconnect_retires_streams_after_delivering_queued_data() -> Result<(), RelayError> {
    let (mut relay, _outgoing, incoming) = fixture(2)?;
    relay.guest(&connect(7, "fixture.test", 8080))?;
    assert!(incoming.try_send(frame(DATA, 1, b"last")).is_ok());
    drop(incoming);
    let mut guest = Guest {
        room: Some(1024),
        packets: Vec::new(),
    };
    relay.poll_guest(&mut guest)?;
    assert_eq!(
        guest.packets,
        [frame(DATA, 7, b"last"), frame(CLOSE, 7, &[DISCONNECTED])]
    );
    assert!(!relay.busy());
    Ok(())
}

#[test]
fn malformed_frames_are_rejected_before_they_reach_transport() -> Result<(), RelayError> {
    let (mut relay, mut outgoing, _incoming) = fixture(1)?;
    for packet in [vec![0; 4], vec![0; MAX_FRAME + 1]] {
        assert!(matches!(relay.guest(&packet), Err(RelayError::Frame)));
    }
    assert!(matches!(outgoing.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    Ok(())
}
