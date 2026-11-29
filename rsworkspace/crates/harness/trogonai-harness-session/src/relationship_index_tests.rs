use super::*;

fn child(id: &str) -> SubagentId {
    SubagentId::new(id).expect("a well-formed child id")
}

fn pending(kind: PendingKind) -> Pending {
    Pending {
        kind,
        slot: 3,
        next_free: NO_SLOT,
        child: child("child-7"),
    }
}

/// A header written the way version 1 and version 2 wrote one.
fn stored_header(version: u32, high_watermark: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(HEADER_MAGIC);
    bytes.extend_from_slice(&version.to_le_bytes());
    if version >= EPOCH_SCHEMA_VERSION {
        bytes.extend_from_slice(&5u64.to_le_bytes());
    }
    bytes.extend_from_slice(&9u64.to_le_bytes());
    bytes.extend_from_slice(&high_watermark.to_le_bytes());
    bytes.extend_from_slice(&NO_SLOT.to_le_bytes());
    for _ in 0..3 {
        bytes.extend_from_slice(&0u64.to_le_bytes());
    }
    bytes.extend_from_slice(&0i128.to_le_bytes());
    bytes.extend_from_slice(&0u64.to_le_bytes());
    bytes.push(0);
    bytes.extend_from_slice(&NO_SLOT.to_le_bytes());
    bytes.extend_from_slice(&NO_SLOT.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes
}

#[test]
fn a_header_comes_back_saying_what_it_was_written_saying() {
    let header = Header {
        storage_epoch: 7,
        generation: 9,
        high_watermark: 4,
        active_count: Some(2),
        free_head: 1,
        delivery_offset: 3,
        migration: Migration {
            inode: 11,
            size: 900,
            mtime_ns: -12,
            offset: 400,
        },
        pending: Some(pending(PendingKind::Allocate)),
    };
    assert_eq!(Header::decode(&header.encode()), Ok(header));
}

#[test]
fn a_header_written_before_the_count_existed_reads_as_not_knowing_it() {
    for version in [LEGACY_SCHEMA_VERSION, EPOCH_SCHEMA_VERSION] {
        let decoded = Header::decode(&stored_header(version, 4)).expect("a stored header");
        assert_eq!(decoded.active_count, None);
        assert_eq!(decoded.generation, 9);
        assert_eq!(decoded.storage_epoch, u64::from(version >= EPOCH_SCHEMA_VERSION) * 5);
    }
}

#[test]
#[should_panic(expected = "active count")]
fn a_header_whose_count_nobody_recomputed_is_not_written_back() {
    let header = Header {
        active_count: None,
        ..Header::default()
    };
    let _ = header.encode();
}

#[test]
fn a_header_that_contradicts_itself_is_refused() {
    let past_the_watermark = Header {
        high_watermark: 2,
        active_count: Some(3),
        ..Header::default()
    };
    assert_eq!(Header::decode(&past_the_watermark.encode()), Err(InvalidIndexError));

    let delivered_past_the_end = Header {
        high_watermark: 2,
        delivery_offset: 3,
        ..Header::default()
    };
    assert_eq!(Header::decode(&delivered_past_the_end.encode()), Err(InvalidIndexError));

    let read_past_the_file = Header {
        migration: Migration {
            size: 10,
            offset: 11,
            ..Migration::default()
        },
        ..Header::default()
    };
    assert_eq!(Header::decode(&read_past_the_file.encode()), Err(InvalidIndexError));
}

#[test]
fn a_pending_operation_naming_no_slot_is_not_one_anything_could_finish() {
    let mut bytes = Header {
        pending: Some(pending(PendingKind::Free)),
        high_watermark: 8,
        ..Header::default()
    }
    .encode();
    let slot_at = bytes.len() - 8 - 8 - 2 - "child-7".len();
    bytes[slot_at..slot_at + 8].copy_from_slice(&NO_SLOT.to_le_bytes());
    assert_eq!(Header::decode(&bytes), Err(InvalidIndexError));
}

#[test]
fn a_header_carrying_no_operation_carries_nothing_of_one() {
    let mut bytes = Header::default().encode();
    let slot_at = bytes.len() - 8 - 8 - 2;
    bytes[slot_at..slot_at + 8].copy_from_slice(&4u64.to_le_bytes());
    assert_eq!(Header::decode(&bytes), Err(InvalidIndexError));
}

#[test]
fn a_stored_child_that_could_name_another_directory_is_refused() {
    let mut bytes = Header {
        pending: Some(Pending {
            child: child("aaaaaaa"),
            ..pending(PendingKind::Allocate)
        }),
        high_watermark: 8,
        ..Header::default()
    }
    .encode();
    let child_at = bytes.len() - "aaaaaaa".len();
    bytes[child_at..].copy_from_slice(b"../evil");
    assert_eq!(Header::decode(&bytes), Err(InvalidIndexError));
}

#[test]
fn bytes_that_are_not_a_header_at_all_are_refused() {
    assert_eq!(Header::decode(&[]), Err(InvalidIndexError));
    assert_eq!(Header::decode(b"TROGONAIRELP01"), Err(InvalidIndexError));

    let mut wrong_version = Header::default().encode();
    wrong_version[HEADER_MAGIC.len()..HEADER_MAGIC.len() + 4].copy_from_slice(&4u32.to_le_bytes());
    assert_eq!(Header::decode(&wrong_version), Err(InvalidIndexError));

    let mut trailing = Header::default().encode();
    trailing.push(0);
    assert_eq!(Header::decode(&trailing), Err(InvalidIndexError));

    let short = Header::default().encode();
    assert_eq!(Header::decode(&short[..short.len() - 1]), Err(InvalidIndexError));
}

#[test]
fn a_page_comes_back_holding_what_it_was_written_holding() {
    let mut page = Page::new(2, 5);
    page.slots[0] = Slot::Occupied {
        child: child("child-a"),
    };
    page.slots[1] = Slot::Free { next_free: 9 };
    page.slots[PAGE_SLOTS - 1] = Slot::Occupied {
        child: child("child-b"),
    };
    assert_eq!(Page::decode(&page.encode(), 2, 5), Ok(page));
}

#[test]
fn a_page_from_somewhere_else_is_not_the_page_that_was_asked_for() {
    let bytes = Page::new(2, 5).encode();
    assert_eq!(Page::decode(&bytes, 3, 5), Err(InvalidIndexError));
    assert_eq!(Page::decode(&bytes, 2, 6), Err(InvalidIndexError));
    assert_eq!(Page::decode(&bytes, 2, 5).map(|page| page.number), Ok(2));
}

#[test]
fn a_slot_that_is_both_taken_and_free_is_refused() {
    let mut page = Page::new(0, 0);
    page.slots[0] = Slot::Occupied {
        child: child("child-a"),
    };
    let mut bytes = page.encode();
    let first_slot = PAGE_MAGIC.len() + 4 + 8 + 8;
    bytes[first_slot + 1..first_slot + 9].copy_from_slice(&7u64.to_le_bytes());
    assert_eq!(Page::decode(&bytes, 0, 0), Err(InvalidIndexError));

    let mut free_with_a_child = page.encode();
    free_with_a_child[first_slot] = 0;
    assert_eq!(Page::decode(&free_with_a_child, 0, 0), Err(InvalidIndexError));

    let mut neither = page.encode();
    neither[first_slot] = 2;
    assert_eq!(Page::decode(&neither, 0, 0), Err(InvalidIndexError));
}

#[test]
fn a_page_that_stops_early_is_refused() {
    let bytes = Page::new(0, 0).encode();
    assert_eq!(Page::decode(&bytes[..bytes.len() - 1], 0, 0), Err(InvalidIndexError));

    let mut trailing = bytes.clone();
    trailing.push(0);
    assert_eq!(Page::decode(&trailing, 0, 0), Err(InvalidIndexError));
}

#[test]
fn a_page_is_named_after_its_number() {
    assert_eq!(page_file_name(0), "relationship-page-0000000000000000.bin");
    assert_eq!(page_file_name(1), "relationship-page-0000000000000001.bin");
    assert_eq!(page_file_name(u64::MAX), "relationship-page-ffffffffffffffff.bin");
}
