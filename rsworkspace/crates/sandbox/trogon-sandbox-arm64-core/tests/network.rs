use trogon_std::env::{ReadEnv, SystemEnv};

use trogon_sandbox_arm64_core::{Fault, Machine};

fn output(machine: &mut Machine, expected: &[u8]) -> Result<(), Fault> {
    let mut received = Vec::new();
    for _ in 0..16384 {
        machine.instruction()?;
        received.extend(machine.take_console());
        if received.len() >= expected.len() {
            break;
        }
    }
    assert_eq!(received, expected);
    Ok(())
}

#[test]
#[ignore = "requires the assembled virtio-net.S firmware"]
fn ethernet_queue_completions_wake_the_guest_and_fork_independently() -> Result<(), Fault> {
    let path = SystemEnv.var_os("SANDBOX_ARM64_NET_FIRMWARE").ok_or(Fault::Image)?;
    let firmware = std::fs::read(path).map_err(|_| Fault::Image)?;
    let mut guest = Machine::boot(&firmware, 2)?;
    guest.attach_read_only_disk(8192, 4096, 0, &[0])?;
    guest.set_network_link(true);
    let mut incoming = [0; 60];
    incoming[..14].copy_from_slice(&[2, 0xdc, 0x72, 0, 0, 1, 2, 0, 0, 0, 0, 2, 0x88, 0xb5]);
    assert!(!guest.receive_frame(&incoming)?);
    output(&mut guest, b"net waiting\n")?;
    assert!(guest.network_tx_pending());
    let tx = guest.take_tx_frame().ok_or(Fault::Device)?;
    assert_eq!(tx.len(), 60);
    assert_eq!(
        &tx[..18],
        &[
            2, 0, 0, 0, 0, 2, 2, 0xdc, 0x72, 0, 0, 1, 0x88, 0xb5, b'p', b'i', b'n', b'g'
        ]
    );
    assert!(!guest.network_tx_pending());
    assert!(guest.take_tx_frame().is_none());

    let mut fork = Machine::restore(&guest.snapshot())?;
    fork.attach_read_only_disk(8192, 4096, 0, &[0])?;
    for (mut machine, payload) in [(guest, b'A'), (fork, b'B')] {
        assert!(machine.take_tx_frame().is_none());
        incoming[14] = payload;
        assert!(machine.receive_frame(&incoming)?);
        assert!(!machine.receive_frame(&incoming)?);
        let mut expected = b"net received ".to_vec();
        expected.push(payload);
        output(&mut machine, &expected)?;
    }
    Ok(())
}
