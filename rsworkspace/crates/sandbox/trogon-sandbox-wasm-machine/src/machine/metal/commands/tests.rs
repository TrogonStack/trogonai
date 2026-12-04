use super::*;

fn record(kind: u16, bytes: usize) -> Vec<u8> {
    let mut record = vec![0; bytes];
    record[..2].copy_from_slice(&kind.to_le_bytes());
    record[4..8].copy_from_slice(&(bytes as u32).to_le_bytes());
    record
}

#[test]
fn lengths_must_be_aligned_and_contained_in_the_commit() {
    for length in [0u32, 4, 12, 24, u32::MAX] {
        let mut bytes = record(1, 16);
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        assert!(matches!(next_command(&mut bytes.as_slice()), Err(Error::Invalid)));
    }
    assert!(matches!(next_command(&mut &[0u8; 7][..]), Err(Error::Invalid)));
}

#[test]
fn bounds_the_command_count_before_execution() {
    let bytes = record(1, 8).repeat(4096);
    assert_eq!(decode(&bytes).ok().map(|v| v.len()), Some(4096));
    assert!(matches!(decode(&[bytes, record(2, 8)].concat()), Err(Error::Limit)));
}

#[test]
fn inline_payload_cannot_read_the_next_record() {
    let mut bytes = record(6, 16);
    bytes[12..16].copy_from_slice(&1u32.to_le_bytes());
    bytes.extend(record(2, 8));
    assert!(matches!(next_command(&mut bytes.as_slice()), Err(Error::Invalid)));
}

#[test]
fn decodes_threads_and_groups_in_order_and_checks_all_axes() -> Result<(), Error> {
    let mut data = Vec::new();
    for kind in [8, 9] {
        let mut bytes = record(kind, 56);
        for (axis, n) in [64u64, 32, 4, 8, 4, 2].into_iter().enumerate() {
            let start = 8 + axis * 8;
            bytes[start..start + 8].copy_from_slice(&n.to_le_bytes());
        }
        data.extend(bytes);
    }
    let mut remaining = data.as_slice();
    for expected_threads in [false, true] {
        let Command::Dispatch {
            grid,
            group,
            as_threads,
        } = next_command(&mut remaining)?
        else {
            return Err(Error::Invalid);
        };
        assert_eq!(grid, [64, 32, 4]);
        assert_eq!(group, [8, 4, 2]);
        assert_eq!(as_threads, expected_threads);
    }
    assert!(remaining.is_empty());
    data[48..56].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(matches!(next_command(&mut data.as_slice()), Err(Error::Invalid)));
    Ok(())
}

#[test]
fn updating_a_buffer_offset_keeps_its_handle() -> Result<(), Error> {
    let mut encoder = Encoder::default();
    assert!(matches!(encoder.set_offset(4, 8), Err(Error::Invalid)));
    encoder.slots.insert(4, Slot::Bytes(vec![1]));
    assert!(matches!(encoder.set_offset(4, 8), Err(Error::Invalid)));
    encoder.slots.insert(4, Slot::Buffer { handle: 11, offset: 0 });
    encoder.set_offset(4, 8)?;
    assert!(matches!(
        encoder.slots.get(&4),
        Some(Slot::Buffer { handle: 11, offset: 8 })
    ));
    Ok(())
}

#[test]
fn blit_ranges_use_checked_ends_and_fill_uses_the_low_byte() -> Result<(), Error> {
    let mut bytes = record(22, 40);
    bytes[8..16].copy_from_slice(&7u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&4u64.to_le_bytes());
    bytes[24..32].copy_from_slice(&8u64.to_le_bytes());
    bytes[32..36].copy_from_slice(&0xabcdef42u32.to_le_bytes());
    assert!(matches!(
        next_command(&mut bytes.as_slice())?,
        Command::Fill {
            dst: 7,
            offset: 4,
            count: 8,
            value: 0x42
        }
    ));
    bytes[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(matches!(next_command(&mut bytes.as_slice()), Err(Error::Invalid)));
    for at in [16, 32] {
        let mut bytes = record(21, 48);
        bytes[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        bytes[40..48].copy_from_slice(&1u64.to_le_bytes());
        assert!(matches!(next_command(&mut bytes.as_slice()), Err(Error::Invalid)));
    }
    Ok(())
}
