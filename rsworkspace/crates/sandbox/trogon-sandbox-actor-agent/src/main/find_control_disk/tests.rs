use super::*;
use std::io::Write;
fn disk(header: &[u8]) -> io::Result<File> {
    let mut file = tempfile::tempfile()?;
    file.set_len(ControlDisk::SIZE as u64)?;
    file.write_all(header)?;
    file.rewind()?;
    Ok(file)
}
#[test]
fn discovery_requires_a_unique_marker_in_either_order() -> io::Result<()> {
    for first in [true, false] {
        let mut list = [disk(b"TRGCTL01")?, disk(b"EFI PART")?];
        if first {
            list.reverse();
        }
        let mut selected = unique_disk(list)?;
        let mut header = [0; 8];
        selected.read_exact(&mut header)?;
        assert!(ControlDisk::has_header(&header));
    }
    assert!(unique_disk([disk(b"TRGCTL01")?, disk(b"TRGCTL01")?]).is_err());
    assert!(unique_disk([disk(b"EFI PART")?]).is_err());
    Ok(())
}
