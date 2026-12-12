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
fn bridge_counters_distinguish_submission_abort_refusal_and_reverse_bytes() -> Result<(), Box<dyn std::error::Error>> {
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
