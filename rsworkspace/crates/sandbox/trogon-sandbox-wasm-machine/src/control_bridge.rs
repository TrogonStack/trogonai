use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::Instant;

use trogon_sandbox_wasm_machine::{Machine, MachineError};
use zeroize::Zeroizing;

use crate::HostError;
use crate::boot_diagnostic::BridgeCounters;

const HOST: &[u8] = b"192.0.2.1";
const MAX_STREAMS: usize = 16;
const PACKET_BYTES: usize = 8192;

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
                    guest_closed,
                } => {
                    if socket.is_none() {
                        match self.listener.accept() {
                            Ok((peer, _)) => {
                                peer.set_nonblocking(true)?;
                                *socket = Some(peer);
                                if let Some(counters) = &mut self.counters {
                                    counters.local_tcp_accepted = counters.local_tcp_accepted.saturating_add(1);
                                }
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                            Err(e) => return Err(e.into()),
                        }
                    }
                    let Some(peer) = socket else { continue };
                    pump(machine, id, peer, pending, *guest_closed, self.counters.as_mut())?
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

fn pump(
    machine: &mut Machine,
    id: u32,
    peer: &mut TcpStream,
    pending: &mut VecDeque<u8>,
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
mod tests {
    use super::*;
    use std::num::{NonZeroU64, NonZeroUsize};
    use std::sync::Arc;
    use std::time::Duration;
    use trogon_sandbox_wasm_machine::{Compression, MachineLimits, Runtime, SparseDisk};

    fn machine() -> Result<Machine, Box<dyn std::error::Error>> {
        let core = wat::parse_str(
            r#"(module
            (memory (export "memory") 1)
            (func (export "wasm_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "wasm_dealloc") (param i32 i32))
            (func (export "vm_configure_disk") (param i64 i32 i32 i32 i32) (result i32) i32.const 0)
            (func (export "vm_restore_snapshot") (param i32 i32) (result i32) i32.const 0)
            (func (export "vm_net_set_connected") (param i32))
            (func (export "vm_net_push_wisp") (param i32 i32))
            (func (export "vm_net_poll") (param f64))
            (func (export "vm_net_drain_wisp") (result i32) i32.const 0)
            (func (export "vm_net_stream_rx_room") (param i32) (result i32) i32.const 8192)
        )"#,
        )?;
        let runtime = Runtime::compile(
            &core,
            MachineLimits {
                memory_bytes: NonZeroUsize::new(65536).ok_or("memory")?,
                fuel_per_operation: NonZeroU64::new(5000).ok_or("fuel")?,
            },
        )?;
        let disk = SparseDisk::new(8192, 4096, Compression::Raw, BTreeMap::from([(0, Arc::from([0]))]))?;
        Ok(runtime.restore_boot_snapshot(disk, b"synthetic")?)
    }

    fn request(id: u32, port: u16) -> Vec<u8> {
        let mut payload = vec![1];
        payload.extend_from_slice(&port.to_le_bytes());
        payload.extend_from_slice(HOST);
        packet(1, id, &payload)
    }

    #[test]
    fn bridge_counters_distinguish_submission_abort_refusal_and_reverse_bytes() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut machine = machine()?;
        let mut bridge = ControlBridge::open(&mut machine, 8110, Zeroizing::new(vec![0; 65536]))?;
        assert!(bridge.counters.is_none());
        bridge.enable_diagnostics(true);
        bridge.on_frame(&mut machine, &request(1, 8111))?;
        bridge.tick(&mut machine)?;
        assert_eq!(bridge.counters().bootstrap_opened, 1);
        assert_eq!(bridge.counters().bootstrap_submitted_bytes, 8192);
        assert_eq!(bridge.counters().bootstrap_fully_submitted, 0);
        bridge.on_frame(&mut machine, &packet(4, 1, &[]))?;
        assert_eq!(bridge.counters().bootstrap_aborted, 1);
        bridge.on_frame(&mut machine, &request(2, 8111))?;
        assert_eq!(bridge.counters().bootstrap_unavailable, 1);
        assert!(!bridge.streams.contains_key(&2));

        let mut full = ControlBridge::open(&mut machine, 8110, Zeroizing::new(vec![0; 65536]))?;
        full.enable_diagnostics(true);
        full.on_frame(&mut machine, &request(1, 8111))?;
        for _ in 0..8 {
            full.tick(&mut machine)?;
        }
        assert_eq!(full.counters().bootstrap_submitted_bytes, 65536);
        assert_eq!(full.counters().bootstrap_fully_submitted, 1);
        assert_eq!(full.counters().bootstrap_aborted, 0);
        assert!(!full.streams.contains_key(&1));
        full.on_frame(&mut machine, &request(3, 8110))?;
        assert_eq!(full.counters().reverse_opened, 1);
        assert_eq!(full.counters().local_tcp_accepted, 0);
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, full.port()?))?;
        client.set_read_timeout(Some(Duration::from_secs(1)))?;
        full.on_frame(&mut machine, &packet(2, 3, b"ping"))?;
        full.tick(&mut machine)?;
        let mut data = [0; 4];
        client.read_exact(&mut data)?;
        assert_eq!(&data, b"ping");
        assert_eq!(full.counters().local_tcp_accepted, 1);
        assert_eq!(full.counters().guest_to_local_bytes, 4);
        client.write_all(b"pong")?;
        let deadline = Instant::now() + Duration::from_secs(1);
        while full.counters().local_to_guest_bytes < 4 && Instant::now() < deadline {
            full.tick(&mut machine)?;
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(full.counters().local_to_guest_bytes, 4);
        drop(client);
        while full.counters().local_read_closed == 0 && Instant::now() < deadline {
            full.tick(&mut machine)?;
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(full.counters().local_read_closed, 1);
        assert!(!full.streams.contains_key(&3));
        Ok(())
    }
}
