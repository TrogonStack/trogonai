mod constants;
use constants::{HOST, MAX_LOCAL_PREFIX_BYTES, MAX_STREAMS, PACKET_BYTES};

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::Instant;

use trogon_sandbox_wasm_machine::{Machine, MachineError};
use zeroize::Zeroizing;

use crate::HostError;
use crate::boot_diagnostic::BridgeCounters;

fn packet(kind: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(kind);
    frame.extend_from_slice(&stream.to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}

enum Stream {
    Bootstrap {
        sector: Zeroizing<Vec<u8>>,
        offset: usize,
    },
    Control {
        socket: Option<TcpStream>,
        pending: VecDeque<u8>,
        inbound: VecDeque<u8>,
        guest_closed: bool,
    },
}

pub(crate) struct ControlBridge {
    listener: TcpListener,
    epoch: Instant,
    port: u16,
    sector: Option<Zeroizing<Vec<u8>>>,
    streams: BTreeMap<u32, Stream>,
    counters: Option<BridgeCounters>,
}

impl ControlBridge {
    pub(crate) fn open(machine: &mut Machine, port: u16, sector: Zeroizing<Vec<u8>>) -> Result<Self, HostError> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        machine.enable_network()?;
        machine.send_frame(&packet(3, 0, &1_u32.to_le_bytes()))?;
        Ok(Self {
            listener,
            epoch: Instant::now(),
            port,
            sector: Some(sector),
            streams: BTreeMap::new(),
            counters: None,
        })
    }

    pub(crate) fn port(&self) -> io::Result<u16> {
        Ok(self.listener.local_addr()?.port())
    }

    pub(crate) fn enable_diagnostics(&mut self, enabled: bool) {
        self.counters = enabled.then(BridgeCounters::default);
    }

    pub(crate) fn counters(&self) -> BridgeCounters {
        self.counters.unwrap_or_default()
    }

    fn remove_stream(&mut self, id: u32) {
        if let Some(Stream::Bootstrap { sector, offset }) = self.streams.remove(&id)
            && offset < sector.len()
            && let Some(counters) = &mut self.counters
        {
            counters.bootstrap_aborted = counters.bootstrap_aborted.saturating_add(1);
        }
    }

    fn waiting_for_local_peer(&self) -> bool {
        self.streams.values().any(|stream| {
            matches!(
                stream,
                Stream::Control {
                    socket: None,
                    guest_closed: false,
                    ..
                }
            )
        })
    }

    fn reject_queued_local_peers(&self) -> Result<(), HostError> {
        for _ in 0..MAX_STREAMS {
            match self.listener.accept() {
                Ok((peer, _)) => drop(peer),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::ConnectionAborted => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn accept_live_peer(&self) -> Result<Option<(TcpStream, Vec<u8>)>, HostError> {
        for _ in 0..MAX_STREAMS {
            match self.listener.accept() {
                Ok((mut peer, _)) => {
                    peer.set_nonblocking(true)?;
                    if let Some(prefix) = live_prefix(&mut peer) {
                        return Ok(Some((peer, prefix)));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) if error.kind() == io::ErrorKind::ConnectionAborted => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(None)
    }

    fn on_frame(&mut self, machine: &mut Machine, frame: &[u8]) -> Result<(), HostError> {
        let [kind, a, b, c, d, payload @ ..] = frame else {
            return Err(HostError::NetworkProtocol);
        };
        let id = u32::from_le_bytes([*a, *b, *c, *d]);
        if id == 0 {
            return Err(HostError::NetworkProtocol);
        }
        match *kind {
            1 => {
                if self.streams.contains_key(&id) {
                    return Err(HostError::NetworkProtocol);
                }
                let stream = match payload {
                    [1, low, high, host @ ..] if host == HOST && self.streams.len() < MAX_STREAMS => {
                        let port = u16::from_le_bytes([*low, *high]);
                        if port == self.port + 1 {
                            if let Some(counters) = &mut self.counters {
                                if self.sector.is_some() {
                                    counters.bootstrap_opened = counters.bootstrap_opened.saturating_add(1);
                                } else {
                                    counters.bootstrap_unavailable = counters.bootstrap_unavailable.saturating_add(1);
                                }
                            }
                            self.sector.take().map(|sector| Stream::Bootstrap { sector, offset: 0 })
                        } else if port == self.port && self.sector.is_none() {
                            if let Some(counters) = &mut self.counters {
                                counters.reverse_opened = counters.reverse_opened.saturating_add(1);
                            }
                            Some(Stream::Control {
                                socket: None,
                                pending: VecDeque::new(),
                                inbound: VecDeque::new(),
                                guest_closed: false,
                            })
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(stream) = stream {
                    self.streams.insert(id, stream);
                } else {
                    machine.send_frame(&packet(4, id, &[0x48]))?;
                }
            }
            2 => {
                if let Some(Stream::Control {
                    pending,
                    guest_closed: false,
                    ..
                }) = self.streams.get_mut(&id)
                {
                    if pending.len() + payload.len() > 65536 {
                        return Err(HostError::NetworkProtocol);
                    }
                    pending.extend(payload);
                } else {
                    self.remove_stream(id);
                    machine.send_frame(&packet(4, id, &[0x48]))?;
                }
            }
            4 => {
                if let Some(Stream::Control {
                    socket: Some(_),
                    guest_closed,
                    ..
                }) = self.streams.get_mut(&id)
                {
                    *guest_closed = true;
                } else {
                    self.remove_stream(id);
                }
            }
            _ => return Err(HostError::NetworkProtocol),
        }
        Ok(())
    }

    pub(crate) fn tick(&mut self, machine: &mut Machine) -> Result<(), HostError> {
        machine.poll_network(self.epoch.elapsed().as_secs_f64() * 1000.0)?;
        for _ in 0..64 {
            let Some(frame) = machine.receive_frame()? else { break };
            self.on_frame(machine, &frame)?;
        }
        let mut accepted = if self.waiting_for_local_peer() {
            self.accept_live_peer()?
        } else {
            self.reject_queued_local_peers()?;
            None
        };
        let mut retired = Vec::new();
        for (&id, stream) in &mut self.streams {
            let keep = match stream {
                Stream::Bootstrap { sector, offset } => {
                    if let Some(room) = machine.receive_room(id)? {
                        let end = (*offset + room.min(PACKET_BYTES)).min(sector.len());
                        if end > *offset {
                            let data = Zeroizing::new(packet(2, id, &sector[*offset..end]));
                            machine.send_frame(&data)?;
                            if let Some(counters) = &mut self.counters {
                                counters.bootstrap_submitted_bytes = counters
                                    .bootstrap_submitted_bytes
                                    .saturating_add((end - *offset) as u64);
                                if end == sector.len() {
                                    counters.bootstrap_fully_submitted =
                                        counters.bootstrap_fully_submitted.saturating_add(1);
                                }
                            }
                            *offset = end;
                        }
                        *offset < sector.len()
                    } else {
                        false
                    }
                }
                Stream::Control {
                    socket,
                    pending,
                    inbound,
                    guest_closed,
                } => {
                    if socket.is_none() {
                        match accepted.take() {
                            Some((peer, prefix)) => {
                                inbound.extend(prefix);
                                *socket = Some(peer);
                                if let Some(counters) = &mut self.counters {
                                    counters.local_tcp_accepted = counters.local_tcp_accepted.saturating_add(1);
                                }
                            }
                            None => continue,
                        }
                    }
                    let Some(peer) = socket else { continue };
                    pump(
                        machine,
                        id,
                        peer,
                        pending,
                        inbound,
                        *guest_closed,
                        self.counters.as_mut(),
                    )?
                }
            };
            if !keep {
                retired.push(id);
            }
        }
        for id in retired {
            self.remove_stream(id);
            machine.send_frame(&packet(4, id, &[2]))?;
        }
        Ok(())
    }
}

fn live_prefix(peer: &mut impl Read) -> Option<Vec<u8>> {
    let mut prefix = Vec::new();
    let mut bytes = [0; PACKET_BYTES];
    loop {
        let remaining = MAX_LOCAL_PREFIX_BYTES - prefix.len();
        if remaining == 0 {
            return Some(prefix);
        }
        match peer.read(&mut bytes[..remaining.min(PACKET_BYTES)]) {
            Ok(0) => return None,
            Ok(n) => prefix.extend_from_slice(&bytes[..n]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Some(prefix),
            Err(_) => return None,
        }
    }
}

fn pump(
    machine: &mut Machine,
    id: u32,
    peer: &mut TcpStream,
    pending: &mut VecDeque<u8>,
    inbound: &mut VecDeque<u8>,
    guest_closed: bool,
    mut counters: Option<&mut BridgeCounters>,
) -> Result<bool, MachineError> {
    if !pending.is_empty() {
        match peer.write(pending.as_slices().0) {
            Ok(0) => {
                if let Some(counters) = &mut counters {
                    counters.local_write_closed = counters.local_write_closed.saturating_add(1);
                }
                return Ok(false);
            }
            Ok(n) => {
                pending.drain(..n);
                if let Some(counters) = &mut counters {
                    counters.guest_to_local_bytes = counters.guest_to_local_bytes.saturating_add(n as u64);
                }
                if pending.is_empty() && !guest_closed {
                    machine.send_frame(&packet(3, id, &1_u32.to_le_bytes()))?;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => {
                if let Some(counters) = &mut counters {
                    counters.local_write_errors = counters.local_write_errors.saturating_add(1);
                }
                return Ok(false);
            }
        }
    }
    if guest_closed {
        return Ok(!pending.is_empty());
    }
    let Some(room) = machine.receive_room(id)? else {
        return Ok(false);
    };
    if room != 0 && !inbound.is_empty() {
        let n = room.min(PACKET_BYTES).min(inbound.len());
        let bytes: Vec<u8> = inbound.drain(..n).collect();
        machine.send_frame(&packet(2, id, &bytes))?;
        if let Some(counters) = &mut counters {
            counters.local_to_guest_bytes = counters.local_to_guest_bytes.saturating_add(n as u64);
        }
        return Ok(true);
    }
    let mut bytes = [0; PACKET_BYTES];
    if room != 0 {
        match peer.read(&mut bytes[..room.min(PACKET_BYTES)]) {
            Ok(0) => {
                if let Some(counters) = &mut counters {
                    counters.local_read_closed = counters.local_read_closed.saturating_add(1);
                }
                return Ok(false);
            }
            Ok(n) => {
                machine.send_frame(&packet(2, id, &bytes[..n]))?;
                if let Some(counters) = &mut counters {
                    counters.local_to_guest_bytes = counters.local_to_guest_bytes.saturating_add(n as u64);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => {
                if let Some(counters) = &mut counters {
                    counters.local_read_errors = counters.local_read_errors.saturating_add(1);
                }
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
