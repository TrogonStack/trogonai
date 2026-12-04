use super::*;

fn record(code: u64, fields: Vec<u64>) -> Record {
    Record {
        code,
        fields,
        blob: Vec::new(),
    }
}

fn add(records: &mut Vec<Record>, code: u64, fields: Vec<u64>) -> u64 {
    records.push(record(code, fields));
    records.len() as u64
}

fn text(records: &mut Vec<Record>, data: &[u8]) -> u64 {
    add(records, 1, data.iter().copied().map(u64::from).collect())
}

fn kernel(roles: [&[u8]; 2], bindings: [u64; 2], order: [u64; 2]) -> Vec<Record> {
    kernel_with_buffer_metadata(roles, bindings, order, &[])
}

fn kernel_with_buffer_metadata(
    roles: [&[u8]; 2],
    bindings: [u64; 2],
    order: [u64; 2],
    metadata: &[(&[u8], u64)],
) -> Vec<Record> {
    kernel_with_metadata(roles, bindings, order, b"air.buffer", metadata)
}

fn kernel_with_metadata(
    roles: [&[u8]; 2],
    bindings: [u64; 2],
    order: [u64; 2],
    metadata_role: &[u8],
    metadata: &[(&[u8], u64)],
) -> Vec<Record> {
    let mut records = Vec::new();
    let func = add(&mut records, 2, vec![99, 0]);
    let ints = (1..=4).map(|id| add(&mut records, 2, vec![7, id])).collect::<Vec<_>>();
    let location = text(&mut records, b"air.location_index");
    let ty = text(&mut records, b"air.arg_type_name");
    let name = text(&mut records, b"air.arg_name");
    let unsigned = text(&mut records, b"uint");
    let mut nodes = Vec::new();
    for (n, role) in roles.into_iter().enumerate() {
        let kind = text(&mut records, role);
        let ordinal = ints[order[n] as usize];
        let mut fields = vec![ordinal, kind];
        if role == b"air.buffer" {
            let access = if n == 0 {
                b"air.read".as_slice()
            } else {
                b"air.read_write".as_slice()
            };
            let access = text(&mut records, access);
            fields.extend([location, ints[bindings[n] as usize], ints[1], access]);
        }
        if role == metadata_role {
            for &(key, value_id) in metadata {
                let key = text(&mut records, key);
                let value = add(&mut records, 2, vec![7, value_id]);
                fields.extend([key, value]);
            }
        }
        let argument_name = text(&mut records, b"air.read");
        fields.extend([name, argument_name, ty, unsigned]);
        nodes.push(add(&mut records, 3, fields));
    }
    nodes.reverse();
    let args = add(&mut records, 3, nodes);
    let returns = add(&mut records, 3, vec![]);
    let descriptor = add(&mut records, 3, vec![func, returns, args]);
    records.push(record(38, vec![4096, 0]));
    records.push(record(39, vec![11, 16, 20]));
    records.push(record(4, b"air.kernel".iter().copied().map(u64::from).collect()));
    records.push(record(10, vec![descriptor - 1]));
    records
}

const INTEGERS: &[Option<u64>] = &[None, Some(0), Some(1), Some(2), Some(9)];

#[test]
fn scalar_buffer_size_metadata_preserves_declared_bindings_and_access() -> Result<(), AirError> {
    let integers = [None, Some(0), Some(1), Some(2), Some(9), Some(4)];
    let records = kernel_with_buffer_metadata(
        [b"air.buffer", b"air.buffer"],
        [3, 2],
        [0, 1],
        &[(b"air.buffer_size", 5)],
    );
    assert_eq!(
        arguments(&records, &integers, 0)?,
        arguments(&kernel([b"air.buffer", b"air.buffer"], [3, 2], [0, 1]), INTEGERS, 0)?
    );
    Ok(())
}

#[test]
fn buffer_size_metadata_rejects_unsupported_sizes_duplicates_and_unknown_keys() {
    let integers = [None, Some(0), Some(1), Some(2), Some(9), Some(4)];
    let fixture = |metadata: &[(&[u8], u64)]| {
        kernel_with_buffer_metadata([b"air.buffer", b"air.buffer"], [3, 2], [0, 1], metadata)
    };
    assert!(matches!(
        arguments(&fixture(&[(b"air.buffer_size", 4)]), &integers, 0),
        Err(AirError::Unsupported)
    ));
    assert!(matches!(
        arguments(
            &fixture(&[(b"air.buffer_size", 5), (b"air.buffer_size", 5)]),
            &integers,
            0
        ),
        Err(AirError::Invalid)
    ));
    assert!(matches!(
        arguments(&fixture(&[(b"air.unknown", 5)]), &integers, 0),
        Err(AirError::Unsupported)
    ));
    assert!(matches!(
        arguments(
            &fixture(&[(b"air.buffer_size", 5), (b"air.arg_type_size", 4)]),
            &integers,
            0
        ),
        Err(AirError::Unsupported)
    ));
    assert!(matches!(
        arguments(&fixture(&[(b"air.buffer_size", 6)]), &integers, 0),
        Err(AirError::Invalid)
    ));
    let position = kernel_with_metadata(
        [b"air.buffer", b"air.thread_position_in_grid"],
        [3, 0],
        [0, 1],
        b"air.thread_position_in_grid",
        &[(b"air.buffer_size", 5)],
    );
    assert!(matches!(arguments(&position, &integers, 0), Err(AirError::Invalid)));
}

#[test]
fn ordered_arguments_use_declared_bindings_and_absolute_value_ids() -> Result<(), AirError> {
    let records = kernel([b"air.buffer", b"air.buffer"], [3, 2], [0, 1]);
    assert_eq!(
        arguments(&records, INTEGERS, 0)?,
        [
            Argument::Buffer {
                binding: 9,
                read_only: true,
                scalar: Scalar::U32,
                address_space: None
            },
            Argument::Buffer {
                binding: 2,
                read_only: false,
                scalar: Scalar::U32,
                address_space: None
            },
        ]
    );
    assert!(arguments(&records, INTEGERS, 99).is_err());
    let grid = kernel([b"air.buffer", b"air.thread_position_in_grid"], [1, 0], [0, 1]);
    assert_eq!(
        arguments(&grid, INTEGERS, 0)?[1],
        Argument::Position {
            coordinate: Coordinate::Global,
            lanes: 1
        }
    );
    Ok(())
}

#[test]
fn rejects_duplicate_bindings_ordinals_and_unrecognized_roles() {
    let bindings = kernel([b"air.buffer", b"air.buffer"], [1, 1], [0, 1]);
    assert!(matches!(arguments(&bindings, INTEGERS, 0), Err(AirError::Invalid)));
    let ordinals = kernel([b"air.buffer", b"air.thread_position_in_grid"], [2, 0], [0, 0]);
    assert!(matches!(arguments(&ordinals, INTEGERS, 0), Err(AirError::Invalid)));
    let texture = kernel([b"air.texture", b"air.buffer"], [0, 2], [0, 1]);
    assert!(matches!(arguments(&texture, INTEGERS, 0), Err(AirError::Unsupported)));
}

#[test]
fn packed_strings_decode_across_byte_boundaries_and_reject_truncation() -> Result<(), AirError> {
    // Width-six VBR groups [3, 33, 1] encode lengths 3 and 33, LSB first.
    let mut blob = vec![0x43, 0x18, 0x00, 0x00];
    blob.extend(b"abc");
    blob.extend([b'x'; 33]);
    let record = Record {
        code: 35,
        fields: vec![2, 4],
        blob,
    };
    let mut entries = Vec::new();
    strings(&record, &mut entries)?;
    assert!(matches!(&entries[0], Metadata::Text(text) if text.as_ref() == b"abc"));
    assert!(matches!(&entries[1], Metadata::Text(text) if text.len() == 33));
    drop(entries);
    let mut broken = record;
    broken.blob.pop();
    assert!(matches!(strings(&broken, &mut Vec::new()), Err(AirError::Invalid)));
    Ok(())
}
