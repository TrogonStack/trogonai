mod commands;
mod device;
mod dispatch;

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::{Machine, MachineError};
use device::Device;

pub(crate) const SHARED_BYTES: usize = 64 << 20;
const MAX_OBJECTS: usize = 8192;
const MAX_LIBRARY: usize = 32 << 20;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("invalid Metal request")]
    Invalid,
    #[error("unsupported Metal operation")]
    Unsupported,
    #[error("Metal resource limit exceeded")]
    Limit,
    #[error("native compute failed: {0}")]
    Device(#[from] device::DeviceError),
    #[error(transparent)]
    Machine(#[from] MachineError),
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn slice(&self, at: usize, n: usize) -> Result<&'a [u8], Error> {
        self.0
            .get(at..at.checked_add(n).ok_or(Error::Invalid)?)
            .ok_or(Error::Invalid)
    }
    fn word<const N: usize>(&self, at: usize) -> Result<[u8; N], Error> {
        self.slice(at, N)?.try_into().map_err(|_| Error::Invalid)
    }
    fn u32(&self, at: usize) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.word(at)?))
    }
    fn u64(&self, at: usize) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.word(at)?))
    }
    fn size(&self, at: usize) -> Result<usize, Error> {
        usize::try_from(self.u64(at)?).map_err(|_| Error::Invalid)
    }
}

enum Slot {
    Buffer { handle: u64, offset: usize },
    Bytes(Vec<u8>),
}

// Functions and pipelines can retain libraries after the guest deletes the library handle.
struct Retained {
    bytes: Box<[u8]>,
    total: Arc<AtomicUsize>,
}

impl Retained {
    fn new(bytes: &[u8], total: &Arc<AtomicUsize>) -> Result<Self, Error> {
        if total.load(Ordering::Relaxed).saturating_add(bytes.len()) > SHARED_BYTES {
            return Err(Error::Limit);
        }
        let bytes: Box<[u8]> = Box::from(bytes);
        total.fetch_add(bytes.len(), Ordering::Relaxed);
        Ok(Self {
            bytes,
            total: total.clone(),
        })
    }
}

impl Drop for Retained {
    fn drop(&mut self) {
        self.total.fetch_sub(self.bytes.len(), Ordering::Relaxed);
    }
}

struct Library {
    code: Retained,
    names: Retained,
}
struct Function {
    library: Arc<Library>,
    name: Retained,
    constants: Retained,
}

#[derive(Default)]
struct Objects {
    buffers: BTreeMap<u64, Range<usize>>,
    libraries: BTreeMap<u64, Arc<Library>>,
    functions: BTreeMap<u64, Arc<Function>>,
    pipelines: BTreeMap<u64, Arc<Function>>,
}

impl Objects {
    fn len(&self) -> usize {
        self.buffers.len() + self.libraries.len() + self.functions.len() + self.pipelines.len()
    }

    fn release(&mut self, packet: &Reader<'_>) -> Result<(), Error> {
        let mut at = 24;
        let mut group = || -> Result<&[[u8; 8]], Error> {
            let n = packet.u32(at)? as usize;
            if n > MAX_OBJECTS {
                return Err(Error::Limit);
            }
            let bytes = packet.slice(at + 4, n * 8)?;
            at += 4 + bytes.len();
            Ok(bytes.as_chunks::<8>().0)
        };
        let (pipelines, functions, libraries, buffers) = (group()?, group()?, group()?, group()?);
        for id in pipelines {
            self.pipelines.remove(&u64::from_le_bytes(*id));
        }
        for id in functions {
            self.functions.remove(&u64::from_le_bytes(*id));
        }
        for id in libraries {
            self.libraries.remove(&u64::from_le_bytes(*id));
        }
        for id in buffers {
            self.buffers.remove(&u64::from_le_bytes(*id));
        }
        Ok(())
    }
}

pub(crate) struct Metal {
    device: Device,
    objects: Objects,
    total: Arc<AtomicUsize>,
    generation: Option<u32>,
    response_capacity: bool,
}

fn translation(m: &mut Machine, length: i32) -> Result<Vec<u8>, Error> {
    match length {
        -95 => Err(Error::Unsupported),
        -7 => Err(Error::Limit),
        n if n > 0 && n as usize <= MAX_LIBRARY => {
            let p = m.call("vm_metal_compile_out_ptr", ())?;
            Ok(m.view(p, n as u32)?.to_vec())
        }
        _ => Err(Error::Invalid),
    }
}

impl Metal {
    pub(crate) fn open(m: &mut Machine) -> Result<Self, MachineError> {
        m.require::<(), u32>(&[
            "vm_metal_shm_ptr",
            "vm_metal_shm_len",
            "vm_metal_reset_gen",
            "vm_metal_has_pending_req",
            "vm_metal_take_req",
            "vm_metal_req_ptr",
            "vm_metal_compile_out_ptr",
        ])?;
        m.require::<(u32, u32), i32>(&["vm_metal_list_metallib_kernels"])?;
        m.require::<(u32, u32, u32, u32, u32, u32, u32, u32, u32, u32), i32>(&["vm_metal_compile_metallib"])?;
        m.require::<(u64, i32, u64, u64, u32, u32), i32>(&["vm_metal_complete_req"])?;
        let device = Device::open().map_err(|e| MachineError::ComputeUnavailable(e.to_string()))?;
        let l = device.limits();
        m.with_input(b"WebGPU compute", |m, p, n| {
            let code = m.call(
                "vm_configure_metal",
                (
                    1u32,
                    p,
                    n,
                    (SHARED_BYTES >> 20) as u32,
                    u64::from(l.max_buffer_bytes).min(SHARED_BYTES as u64),
                    l.workgroup_size[0],
                    l.workgroup_size[1],
                    l.workgroup_size[2],
                    l.workgroup_storage_bytes,
                    l.min_storage_offset_alignment,
                    l.max_workgroups_per_dimension,
                    1u32,
                ),
            )?;
            m.check(code)
        })?;
        Ok(Self {
            device,
            objects: Objects::default(),
            total: Arc::default(),
            generation: None,
            response_capacity: m.has_export("vm_metal_response_capacity"),
        })
    }

    pub(crate) fn busy(&self) -> bool {
        self.objects.len() != 0
    }

    pub(crate) fn tick(&mut self, m: &mut Machine) -> Result<(), MachineError> {
        let generation = m.call("vm_metal_reset_gen", ())?;
        if self.generation != Some(generation) {
            self.objects = Objects::default();
            self.generation = Some(generation);
        }
        for _ in 0..32 {
            if m.call::<_, u32>("vm_metal_has_pending_req", ())? == 0 {
                break;
            }
            let n: u32 = m.call("vm_metal_take_req", ())?;
            if n == 0 {
                break;
            }
            if !(24..=(MAX_LIBRARY as u32 + 40)).contains(&n) {
                return Err(MachineError::InvalidBuffer);
            }
            let p = m.call("vm_metal_req_ptr", ())?;
            let bytes = m.view(p, n)?.to_vec();
            let r = Reader(&bytes);
            let id = r.u64(0).map_err(|_| MachineError::InvalidBuffer)?;
            let (status, arg, extra) = match self.handle(m, &r) {
                Ok((arg, extra)) => (0, arg, extra),
                Err(Error::Machine(e)) => return Err(e),
                Err(e) => {
                    if std::env::var_os("SANDBOX_COMPUTE_DIAGNOSTICS").is_some() {
                        let operation = r.u32(8).map_err(|_| MachineError::InvalidBuffer)?;
                        eprintln!("sandbox compute request failure: id={id} operation={operation} error={e:?}");
                    }
                    let status = match e {
                        Error::Invalid | Error::Device(device::DeviceError::Invalid(_)) => -22,
                        Error::Unsupported => -95,
                        Error::Limit => -7,
                        _ => -101,
                    };
                    (status, 0, e.to_string().bytes().take(256).collect())
                }
            };
            if id != 0 {
                let code = m.with_input(&extra, |m, p, n| {
                    m.call("vm_metal_complete_req", (id, status, arg, 0u64, p, n))
                })?;
                m.check(code)?;
            }
        }
        Ok(())
    }

    fn handle(&mut self, m: &mut Machine, r: &Reader<'_>) -> Result<(u64, Vec<u8>), Error> {
        let h = r.u64(16)?;
        let op = r.u32(8)?;
        if matches!(op, 1 | 3 | 5 | 7) && self.objects.len() >= MAX_OBJECTS {
            return Err(Error::Limit);
        }
        match op {
            1 => {
                let (start, allocated, size) = (r.size(24)?, r.size(32)?, r.size(40)?);
                let capacity = m.metal_memory()?.len();
                if size == 0 || size > allocated || start.checked_add(allocated).is_none_or(|end| end > capacity) {
                    return Err(Error::Invalid);
                }
                self.objects.buffers.insert(h, start..start + size);
            }
            2 => {
                self.objects.buffers.remove(&h);
            }
            3 => {
                let bytes = r.slice(28, r.u32(24)? as usize)?;
                let code = Retained::new(bytes, &self.total)?;
                let length = m.with_input(bytes, |m, p, n| m.call("vm_metal_list_metallib_kernels", (p, n)))?;
                let mut names = translation(m, length)?;
                let retained = Retained::new(&names, &self.total)?;
                if self.response_capacity {
                    let capacity = m.call::<_, u32>("vm_metal_response_capacity", ())? as usize;
                    names.truncate(capacity);
                    names.truncate(names.iter().rposition(|b| *b == 0).map_or(0, |n| n + 1));
                }
                self.objects
                    .libraries
                    .insert(h, Arc::new(Library { code, names: retained }));
                return Ok((0, names));
            }
            4 => {
                self.objects.libraries.remove(&h);
            }
            5 => {
                let lib = self.objects.libraries.get(&r.u64(24)?).ok_or(Error::Invalid)?;
                let name = r.slice(40, r.u32(32)? as usize)?;
                if name.is_empty() || !lib.names.bytes.split(|b| *b == 0).any(|v| v == name) {
                    return Err(Error::Invalid);
                }
                let mut constants = r.u32(36)?.to_le_bytes().to_vec();
                constants.extend_from_slice(&r.0[40 + name.len()..]);
                self.objects.functions.insert(
                    h,
                    Arc::new(Function {
                        library: lib.clone(),
                        name: Retained::new(name, &self.total)?,
                        constants: Retained::new(&constants, &self.total)?,
                    }),
                );
            }
            6 => {
                self.objects.functions.remove(&h);
            }
            7 => {
                let f = self.objects.functions.get(&r.u64(24)?).ok_or(Error::Invalid)?;
                self.objects.pipelines.insert(h, f.clone());
                return Ok((
                    (1u64 << 32) | u64::from(self.device.limits().max_invocations),
                    Vec::new(),
                ));
            }
            8 => {
                self.objects.pipelines.remove(&h);
            }
            9 => commands::commit(self, m, r.slice(36, r.u32(32)? as usize)?)?,
            10 => {} // Dispatch returns after the device completes readback.
            11 => self.objects.release(r)?,
            _ => return Err(Error::Unsupported),
        }
        Ok((0, Vec::new()))
    }
}
