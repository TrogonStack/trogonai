use trogon_std::env::{ReadEnv, SystemEnv};

use trogon_sandbox_arm64_core::{Fault, GpuConfig, Machine};

fn word(req: &[u8], p: usize) -> Result<u64, Fault> {
    Ok(u64::from_le_bytes(req[p..p + 8].try_into().map_err(|_| Fault::Device)?))
}

#[derive(Default)]
struct BufferHost {
    buffer: Option<(u64, usize)>,
    filled: bool,
    closed: bool,
}

impl BufferHost {
    fn tick(&mut self, guest: &mut Machine) -> Result<(), Fault> {
        let Some(req) = guest.take_gpu_request().map(<[u8]>::to_vec) else {
            return Ok(());
        };
        assert!(guest.gpu_busy());
        assert!(matches!(guest.try_snapshot(), Err(Fault::Snapshot)));
        let id = word(&req, 0)?;
        match u32::from_le_bytes(req[8..12].try_into().map_err(|_| Fault::Device)?) {
            1 => {
                assert_eq!((word(&req, 32)?, word(&req, 40)?), (16384, 4096));
                self.buffer = Some((word(&req, 16)?, word(&req, 24)? as usize));
            }
            9 => {
                let (buffer, offset) = self.buffer.ok_or(Fault::Device)?;
                let record = &req[36..];
                assert_eq!(u16::from_le_bytes([record[0], record[1]]), 22);
                assert_eq!((word(record, 8)?, word(record, 16)?, word(record, 24)?), (buffer, 0, 1));
                let shm = guest.gpu_shared_memory_mut().ok_or(Fault::Device)?;
                assert_eq!(shm[offset], b'P');
                shm[offset] = record[32];
                self.filled = true;
            }
            11 => {
                self.buffer = None;
                self.closed = true;
            }
            _ => return Err(Fault::Device),
        }
        guest.complete_gpu_request(id, 0, (0, 0), &[])?;
        assert!(guest.complete_gpu_request(id, 0, (0, 0), &[]).is_err());
        Ok(())
    }

    fn output(&mut self, guest: &mut Machine, expected: &[u8]) -> Result<(), Fault> {
        let mut received = Vec::new();
        for _ in 0..16384 {
            guest.instruction()?;
            self.tick(guest)?;
            received.extend(guest.take_console());
            if received.len() >= expected.len() {
                break;
            }
        }
        assert_eq!(received, expected);
        Ok(())
    }
}

#[test]
#[ignore = "requires the assembled virtio-gpu.S buffer-only firmware"]
fn guest_gpu_completions_reset_and_idle_forks() -> Result<(), Fault> {
    let path = SystemEnv.var_os("SANDBOX_ARM64_GPU_FIRMWARE").ok_or(Fault::Image)?;
    let firmware = std::fs::read(path).map_err(|_| Fault::Image)?;
    let mut guest = Machine::boot(&firmware, 2)?;
    guest.attach_read_only_disk(8192, 4096, 0, &[0])?;
    guest.configure_gpu(GpuConfig {
        label: "test compute".into(),
        shared_mib: 16,
        max_buffer: 1 << 20,
        threads: [256, 256, 64],
        local_memory: 16384,
        alignment: 256,
        grid: 65535,
        binary_libraries: false,
    })?;
    let mut host = BufferHost::default();
    host.output(&mut guest, b"gpu active\n")?;
    assert!(guest.gpu_busy());
    let generation = guest.gpu_reset_generation();
    guest.console_input(b"g");
    host.output(&mut guest, b"gpu idle Z\n")?;
    assert!(host.filled && host.closed && !guest.gpu_busy());
    assert_eq!(guest.gpu_reset_generation(), generation + 1);
    let mut fork = Machine::restore(&guest.try_snapshot()?)?;
    fork.attach_read_only_disk(8192, 4096, 0, &[0])?;
    for (mut machine, input, expected) in [(guest, b"?a?", b"IAA"), (fork, b"?b?", b"IBB")] {
        machine.console_input(input);
        host.output(&mut machine, expected)?;
    }
    Ok(())
}
