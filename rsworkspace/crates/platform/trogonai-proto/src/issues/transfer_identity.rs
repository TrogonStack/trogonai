use sha2::{Digest, Sha256};

pub fn transfer_identity_digest(
    source_board: &str,
    source_id: &str,
    source_number: u64,
    destination_board: &str,
    actor: &str,
    key: &str,
    expected: Option<u64>,
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"trogonai.board.issues.transfer.v1");
    hash_field(&mut digest, source_board.as_bytes());
    hash_field(&mut digest, source_id.as_bytes());
    digest.update(source_number.to_be_bytes());
    hash_field(&mut digest, destination_board.as_bytes());
    hash_field(&mut digest, actor.as_bytes());
    hash_field(&mut digest, key.as_bytes());
    match expected {
        Some(expected) => {
            digest.update([1]);
            digest.update(expected.to_be_bytes());
        }
        None => digest.update([0]),
    }
    hex::encode(digest.finalize())
}
fn hash_field(digest: &mut Sha256, value: &[u8]) {
    digest.update((value.len() as u64).to_be_bytes());
    digest.update(value);
}
