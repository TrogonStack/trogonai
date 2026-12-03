#[cfg(test)]
#[path = "relay/tests.rs"]
mod tests;
#[path = "relay/transport.rs"]
mod transport;

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::str::FromStr;
use trogon_sandbox_wasm_machine::{Machine, MachineError};

const MAX_FRAME: usize = 65_536;
const MAX_STREAMS: usize = 32;
const STREAM_WINDOW: usize = 1 << 20;
const MAX_CREDIT: u32 = 64;
const CONNECT: u8 = 1;
const DATA: u8 = 2;
const CONTINUE: u8 = 3;
const CLOSE: u8 = 4;
const REFUSED: u8 = 0x48;
const OVERFLOW: u8 = 0x49;
const DISCONNECTED: u8 = 3;

#[derive(Debug, thiserror::Error)]
pub(super) enum RelayError {
    #[error("expected an exact ASCII host and TCP port in host:port form")]
    Destination,
    #[error("relay requires wss or loopback ws, with no credentials or fragment")]
    Endpoint,
    #[error("relay Origin must be an HTTP or HTTPS origin")]
    Origin,
    #[error("could not establish the WebSocket relay or receive its Wisp credit window")]
    Handshake,
    #[error("relay handshake timed out")]
    Timeout,
    #[error("invalid Wisp frame")]
    Frame,
    #[error("relay transport failed to start: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Machine(#[from] MachineError),
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Destination {
    host: String,
    port: u16,
}

impl Destination {
    fn new(host: &str, port: u16) -> Result<Self, RelayError> {
        if port == 0
            || host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return Err(RelayError::Destination);
        }
        Ok(Self {
            host: host.to_ascii_lowercase(),
            port,
        })
    }
}

impl FromStr for Destination {
    type Err = RelayError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (host, port) = value.rsplit_once(':').ok_or(RelayError::Destination)?;
        if !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(RelayError::Destination);
        }
        Self::new(host, port.parse().map_err(|_| RelayError::Destination)?)
    }
}

struct Stream {
    remote: u32,
    buffered: VecDeque<u8>,
    credit: u32,
    report_credit: bool,
    ended: Option<u8>,
}

pub(super) struct Relay {
    socket: transport::Transport,
    grants: HashSet<Destination>,
    streams: BTreeMap<u32, Stream>,
    next_remote: Option<u32>,
    initial_credit: u32,
}

fn frame(kind: u8, id: u32, data: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(5 + data.len());
    packet.push(kind);
    packet.extend_from_slice(&id.to_le_bytes());
    packet.extend_from_slice(data);
    packet
}

fn parse(packet: &[u8]) -> Result<(u8, u32, &[u8]), RelayError> {
    if !(5..=MAX_FRAME).contains(&packet.len()) {
        return Err(RelayError::Frame);
    }
    Ok((
        packet[0],
        u32::from_le_bytes([packet[1], packet[2], packet[3], packet[4]]),
        &packet[5..],
    ))
}

fn credit(data: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(data.try_into().ok()?).min(MAX_CREDIT))
}

impl Relay {
    pub(super) fn open(endpoint: &str, grants: &[Destination], origin: Option<&str>) -> Result<Self, RelayError> {
        let (socket, initial_credit) = transport::Transport::open(endpoint, origin)?;
        Ok(Self {
            socket,
            initial_credit,
            grants: grants.iter().cloned().collect(),
            streams: BTreeMap::new(),
            next_remote: Some(1),
        })
    }

    pub(super) fn busy(&self) -> bool {
        !self.streams.is_empty()
    }

    pub(super) fn ready(&self) -> bool {
        self.socket.ready()
    }

    fn send_close(&mut self, remote: u32, reason: u8) {
        if !self.socket.send(frame(CLOSE, remote, &[reason])) {
            self.socket.stop();
        }
    }

    fn retire(&mut self, id: u32, reason: u8) -> Vec<u8> {
        if let Some(stream) = self.streams.remove(&id) {
            self.send_close(stream.remote, reason);
        }
        frame(CLOSE, id, &[reason])
    }

    pub(super) fn guest(&mut self, packet: &[u8]) -> Result<Option<Vec<u8>>, RelayError> {
        let (kind, id, data) = parse(packet)?;
        if id == 0 {
            return Ok(None);
        }
        if kind == CONNECT {
            return Ok(Some(self.connect(id, data)));
        }
        let Some(stream) = self.streams.get_mut(&id) else {
            return Ok(None);
        };
        if kind == CLOSE {
            let reason = data.first().copied().unwrap_or(DISCONNECTED);
            self.retire(id, reason);
        } else if kind == DATA && stream.ended.is_none() {
            if stream.credit == 0 || !self.socket.send(frame(DATA, stream.remote, data)) {
                return Ok(Some(self.retire(id, OVERFLOW)));
            }
            stream.credit -= 1;
        }
        Ok(None)
    }

    fn connect(&mut self, id: u32, data: &[u8]) -> Vec<u8> {
        if self.streams.contains_key(&id) || self.streams.len() >= MAX_STREAMS {
            return self.retire(id, REFUSED);
        }
        let [1, lo, hi, host @ ..] = data else {
            return frame(CLOSE, id, &[REFUSED]);
        };
        let dest = std::str::from_utf8(host)
            .ok()
            .and_then(|s| Destination::new(s, u16::from_le_bytes([*lo, *hi])).ok());
        if !dest.is_some_and(|dest| self.grants.contains(&dest)) {
            return frame(CLOSE, id, &[REFUSED]);
        }
        // A guest may reuse an ID while the relay still has replies in flight for its previous stream.
        let Some(remote) = self.next_remote else {
            return frame(CLOSE, id, &[REFUSED]);
        };
        if !self.socket.send(frame(CONNECT, remote, data)) {
            return frame(CLOSE, id, &[REFUSED]);
        }
        self.next_remote = remote.checked_add(1);
        self.streams.insert(
            id,
            Stream {
                remote,
                buffered: VecDeque::new(),
                credit: self.initial_credit,
                report_credit: false,
                ended: None,
            },
        );
        frame(CONTINUE, id, &self.initial_credit.to_le_bytes())
    }

    fn remote(&mut self, packet: &[u8]) -> Result<(), RelayError> {
        let (kind, remote, data) = parse(packet)?;
        if remote == 0 {
            if kind == CONTINUE {
                self.initial_credit = credit(data).ok_or(RelayError::Frame)?;
            }
            return Ok(());
        }
        let Some(stream) = self.streams.values_mut().find(|stream| stream.remote == remote) else {
            return Ok(());
        };
        if stream.ended.is_some() {
            return Ok(());
        }
        match kind {
            CONTINUE if data.len() == 4 => {
                stream.credit = credit(data).ok_or(RelayError::Frame)?;
                stream.report_credit = true;
            }
            DATA if data.len() <= STREAM_WINDOW - stream.buffered.len() => stream.buffered.extend(data),
            CLOSE if data.len() == 1 => stream.ended = Some(data[0]),
            _ => {
                stream.ended = Some(OVERFLOW);
                stream.buffered.clear();
                self.send_close(remote, OVERFLOW);
            }
        }
        Ok(())
    }

    pub(super) fn poll(&mut self, machine: &mut Machine) -> Result<(), RelayError> {
        self.poll_guest(machine)
    }

    fn poll_guest(&mut self, guest: &mut impl GuestFrames) -> Result<(), RelayError> {
        for _ in 0..64 {
            match self.socket.incoming.try_recv() {
                Ok(packet) => {
                    if self.remote(&packet).is_err() {
                        self.socket.stop();
                    }
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    for stream in self.streams.values_mut() {
                        stream.ended.get_or_insert(DISCONNECTED);
                    }
                    break;
                }
            }
        }
        let ids: Vec<_> = self.streams.keys().copied().collect();
        for id in ids {
            let Some(room) = guest.room(id)? else {
                guest.deliver(&self.retire(id, 2))?;
                continue;
            };
            let Some(stream) = self.streams.get_mut(&id) else {
                continue;
            };
            if stream.report_credit {
                guest.deliver(&frame(CONTINUE, id, &stream.credit.to_le_bytes()))?;
                stream.report_credit = false;
            }
            let n = room.min(16384).min(stream.buffered.len());
            if n > 0 {
                let bytes: Vec<_> = stream.buffered.drain(..n).collect();
                guest.deliver(&frame(DATA, id, &bytes))?;
            }
            if stream.buffered.is_empty()
                && let Some(reason) = stream.ended
            {
                guest.deliver(&frame(CLOSE, id, &[reason]))?;
                self.streams.remove(&id);
            }
        }
        Ok(())
    }
}

trait GuestFrames {
    fn room(&mut self, id: u32) -> Result<Option<usize>, RelayError>;
    fn deliver(&mut self, frame: &[u8]) -> Result<(), RelayError>;
}

impl GuestFrames for Machine {
    fn room(&mut self, id: u32) -> Result<Option<usize>, RelayError> {
        Ok(self.receive_room(id)?)
    }
    fn deliver(&mut self, frame: &[u8]) -> Result<(), RelayError> {
        Ok(self.send_frame(frame)?)
    }
}
