use std::fs;
use std::io::Read;

use crate::pack_raw_disk;
use flate2::read::DeflateDecoder;

#[test]
fn imported_sparse_disk_matches_the_managed_identity_and_exact_tail() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let input = temp.path().join("raw");
    let output = temp.path().join("packed");
    let mut raw = vec![0; 4096 * 2 + 512];
    raw[0] = 0x91;
    raw[8192] = 0xfe;
    fs::write(&input, &raw)?;
    let digest = pack_raw_disk(&input, &output, 4096)?;
    assert_eq!(super::load(&output.join("disk.json"))?.digest(), &digest);
    assert!(!output.join("chunks/1.bin").exists());
    for (index, expected) in [(0, &raw[..4096]), (2, &raw[8192..])] {
        let file = fs::File::open(output.join(format!("chunks/{index}.bin")))?;
        let mut bytes = Vec::new();
        DeflateDecoder::new(file).read_to_end(&mut bytes)?;
        assert_eq!(bytes, expected);
    }
    assert!(pack_raw_disk(&input, &output, 4096).is_err());
    assert_eq!(super::load(&output.join("disk.json"))?.digest(), &digest);
    Ok(())
}
