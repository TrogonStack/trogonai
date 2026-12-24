mod constants;

pub use constants::DISK_BASE;

use crate::Fault;
use std::io::Read;

enum Encoding {
    Raw,
    Deflate,
}

pub struct Rom {
    pub size: u64,
    chunk: u32,
    codec: Encoding,
    bitmap: Vec<u8>,
    cache: Option<(u32, Vec<u8>)>,
}

impl Rom {
    pub fn new(size: u64, chunk: u32, codec: u32, bitmap: &[u8]) -> Result<Self, Fault> {
        let codec = match codec {
            0 => Encoding::Raw,
            2 => Encoding::Deflate,
            _ => return Err(Fault::Device),
        };
        if size == 0 || !(4096..=4194304).contains(&chunk) || !chunk.is_power_of_two() {
            return Err(Fault::Device);
        }
        let entries = size.div_ceil(u64::from(chunk));
        if entries > u64::from(u32::MAX) || entries.div_ceil(8) != bitmap.len() as u64 {
            return Err(Fault::Device);
        }
        Ok(Self {
            size,
            chunk,
            codec,
            bitmap: bitmap.to_vec(),
            cache: None,
        })
    }
    pub fn byte(&mut self, offset: u64) -> Result<u8, Fault> {
        if offset >= self.size {
            return Err(Fault::Device);
        }
        let idx = (offset / u64::from(self.chunk)) as u32;
        if self.bitmap[(idx / 8) as usize] & (1 << (idx % 8)) == 0 {
            return Ok(0);
        }
        if self.cache.as_ref().is_none_or(|(i, _)| *i != idx) {
            let expected = (self.size - u64::from(idx) * u64::from(self.chunk)).min(u64::from(self.chunk)) as usize;
            let packed = fetch(idx, self.chunk as usize + 65536)?;
            let raw = match self.codec {
                Encoding::Raw => packed,
                Encoding::Deflate => {
                    let mut out = Vec::with_capacity(expected);
                    flate2::read::DeflateDecoder::new(packed.as_slice())
                        .take(u64::from(self.chunk) + 1)
                        .read_to_end(&mut out)
                        .map_err(|_| Fault::Device)?;
                    out
                }
            };
            if raw.len() < expected || raw.len() > self.chunk as usize {
                return Err(Fault::Device);
            }
            self.cache = Some((idx, raw));
        }
        self.cache
            .as_ref()
            .and_then(|(_, d)| d.get((offset % u64::from(self.chunk)) as usize))
            .copied()
            .ok_or(Fault::Device)
    }
}

#[cfg(target_arch = "wasm32")]
fn fetch(index: u32, capacity: usize) -> Result<Vec<u8>, Fault> {
    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        fn host_fetch_disk_chunk(index: u32, dst: *mut u8, capacity: u32) -> i32;
    }
    let mut data = vec![0; capacity];
    // The host writes at most the supplied region of module memory.
    let count = unsafe { host_fetch_disk_chunk(index, data.as_mut_ptr(), capacity as u32) };
    let count = usize::try_from(count)
        .ok()
        .filter(|n| *n <= capacity)
        .ok_or(Fault::Device)?;
    data.truncate(count);
    Ok(data)
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch(_: u32, _: usize) -> Result<Vec<u8>, Fault> {
    Err(Fault::Device)
}
