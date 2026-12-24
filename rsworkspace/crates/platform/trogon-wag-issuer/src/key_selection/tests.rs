use std::time::{Duration, SystemTime};

use trogon_key_management::{JwsAlgorithm, KeyVersion};

use super::*;

const HOUR: Duration = Duration::from_secs(3600);

fn at(hours: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000) + HOUR * hours as u32
}

/// Versions created at the given hours.
fn versions(created: &[u64]) -> Vec<VerificationKey> {
    created
        .iter()
        .enumerate()
        .map(|(index, hours)| {
            VerificationKey::new(
                KeyVersion::new(index as u32 + 1).unwrap(),
                JwsAlgorithm::Es256,
                vec![index as u8],
                at(*hours),
            )
        })
        .collect()
}

fn numbers(keys: &[VerificationKey]) -> Vec<u32> {
    keys.iter().map(|key| key.version().get()).collect()
}

fn check(created: &[u64], now: u64, signing: u32, published: &[u32]) {
    let versions = versions(created);
    let selection = select_keys(&versions, at(now)).unwrap();
    assert_eq!(selection.signing.version().get(), signing, "signing at hour {now}");
    assert_eq!(numbers(selection.published), published, "published at hour {now}");
}

#[test]
fn the_first_version_signs_at_once() {
    check(&[100], 100, 1, &[1]);
}

#[test]
fn a_new_version_is_published_a_day_before_it_signs_and_the_old_one_lingers_a_day() {
    let created = [0, 100];
    check(&created, 101, 1, &[1, 2]);
    check(&created, 123, 1, &[1, 2]);
    check(&created, 124, 2, &[1, 2]);
    check(&created, 147, 2, &[1, 2]);
    check(&created, 148, 2, &[2]);
}

#[test]
fn back_to_back_rotations_publish_every_waiting_version() {
    check(&[0, 100, 110], 115, 1, &[1, 2, 3]);
    check(&[0, 100, 110], 130, 2, &[1, 2, 3]);
    check(&[0, 100, 110], 134, 3, &[1, 2, 3]);
}

#[test]
fn the_cap_keeps_the_signing_version_and_drops_the_oldest_first() {
    // Version 2 signs; versions 3..=10 wait. Nine are due, the cap is eight.
    let created = [0, 100, 130, 131, 132, 133, 134, 135, 136, 137];
    let versions = versions(&created);
    let selection = select_keys(&versions, at(140)).unwrap();
    assert_eq!(selection.signing.version().get(), 2);
    assert_eq!(numbers(selection.published), vec![2, 3, 4, 5, 6, 7, 8, 9]);
}

#[test]
fn nothing_to_choose_from_is_no_selection() {
    assert!(select_keys(&[], at(0)).is_none());
}

#[test]
fn the_lead_waiver_belongs_to_version_one_not_the_oldest_held_version() {
    // Version 1 trimmed while version 2 is still in its lead.
    let held = vec![VerificationKey::new(
        KeyVersion::new(2).unwrap(),
        JwsAlgorithm::Es256,
        vec![2],
        at(0),
    )];
    assert_eq!(select_keys(&held, at(1)), None);
    assert_eq!(select_keys(&held, at(24)).unwrap().signing.version().get(), 2);
}
