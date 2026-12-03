use super::config::GpuConfig;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

const INVALID: i32 = -22;
const MISSING: i32 = -2;
const FULL: i32 = -28;
const UNSUPPORTED: i32 = -95;

#[derive(Clone)]
pub(super) enum Object {
    Buffer(Range<usize>),
    Queue { submitted: u64 },
    Library(usize),
    Function,
    Pipeline,
}
impl Object {
    fn host_kind(&self) -> Option<u32> {
        match self {
            Self::Buffer(_) => Some(1),
            Self::Library(_) => Some(3),
            Self::Function => Some(5),
            Self::Pipeline => Some(7),
            Self::Queue { .. } => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Resources {
    clients: BTreeSet<u32>,
    objects: BTreeMap<u64, (u32, Object)>,
    next: u64,
}
pub(super) enum Effect {
    None,
    Open(u32),
    Close(u32),
    Insert(u64, u32, Object),
    Delete(u64),
}
pub(super) struct Command {
    pub effect: Effect,
    pub host: Option<(u32, u64, Vec<u8>)>,
    pub handle: u64,
    pub arg0: u64,
    pub arg1: u64,
    pub extra: Vec<u8>,
}
impl Command {
    pub(super) fn plain(effect: Effect) -> Self {
        Self {
            effect,
            host: None,
            handle: 0,
            arg0: 0,
            arg1: 0,
            extra: Vec::new(),
        }
    }
}
fn n32(bytes: &[u8], i: usize) -> Result<u32, i32> {
    Ok(u32::from_le_bytes(
        bytes.get(i..i + 4).and_then(|s| s.try_into().ok()).ok_or(INVALID)?,
    ))
}
fn n64(bytes: &[u8], i: usize) -> Result<u64, i32> {
    Ok(u64::from_le_bytes(
        bytes.get(i..i + 8).and_then(|s| s.try_into().ok()).ok_or(INVALID)?,
    ))
}
impl Resources {
    pub fn busy(&self) -> bool {
        !self.clients.is_empty() || !self.objects.is_empty()
    }
    fn alloc_id(&mut self) -> Result<u64, i32> {
        if self.objects.len() >= 8192 {
            return Err(FULL);
        }
        self.next = self.next.checked_add(1).ok_or(FULL)?;
        Ok(self.next)
    }
    fn get(&self, client: u32, id: u64) -> Result<&Object, i32> {
        self.objects
            .get(&id)
            .filter(|(owner, _)| *owner == client)
            .map(|(_, v)| v)
            .ok_or(MISSING)
    }
    fn space(&self, bytes: usize, total: usize) -> Result<Range<usize>, i32> {
        let mut regions: Vec<_> = self
            .objects
            .values()
            .filter_map(|(_, v)| {
                if let Object::Buffer(r) = v {
                    Some(r.clone())
                } else {
                    None
                }
            })
            .collect();
        regions.sort_unstable_by_key(|r| r.start);
        let mut pos = 0usize;
        for r in regions {
            if r.start.saturating_sub(pos) >= bytes {
                break;
            }
            pos = r.end;
        }
        let end = pos.checked_add(bytes).filter(|n| *n <= total).ok_or(FULL)?;
        Ok(pos..end)
    }
    fn release(&mut self, id: u64, shm: &mut [u8]) {
        if let Some((_, Object::Buffer(r))) = self.objects.remove(&id) {
            shm[r].fill(0);
        }
    }
    pub fn apply(&mut self, effect: Effect, shm: &mut [u8]) {
        match effect {
            Effect::None => {}
            Effect::Open(c) => {
                self.clients.insert(c);
            }
            Effect::Insert(id, c, o) => {
                if let Object::Buffer(range) = &o {
                    shm[range.clone()].fill(0);
                }
                self.objects.insert(id, (c, o));
            }
            Effect::Delete(id) => self.release(id, shm),
            Effect::Close(c) => {
                let ids: Vec<_> = self.objects.iter().filter(|(_, v)| v.0 == c).map(|(&k, _)| k).collect();
                for id in ids {
                    self.release(id, shm);
                }
                self.clients.remove(&c);
            }
        }
    }

    pub fn prepare(&mut self, input: &[u8], cfg: &GpuConfig) -> Result<Command, i32> {
        if input.len() < 40 || n32(input, 0)? != 0x4b4d544c || n32(input, 4)? != 1 {
            return Err(INVALID);
        }
        let op = n32(input, 8)?;
        let client = n32(input, 12)?;
        let object = n64(input, 16)?;
        let arg = n64(input, 24)?;
        let data = &input[40..];
        if op != 1 && op != 2 && !self.clients.contains(&client) {
            return Err(MISSING);
        }
        let mut cmd = Command::plain(Effect::None);
        match op {
            1 => cmd.extra = cfg.info(),
            2 => {
                if self.clients.len() >= 256 && !self.clients.contains(&client) {
                    return Err(FULL);
                }
                cmd.effect = Effect::Open(client);
            }
            3 => {
                let mut payload = Vec::new();
                for kind in [7, 5, 3, 1] {
                    let ids: Vec<u64> = self
                        .objects
                        .iter()
                        .filter(|(_, v)| v.0 == client && v.1.host_kind() == Some(kind))
                        .map(|(&id, _)| id)
                        .collect();
                    payload.extend((ids.len() as u32).to_le_bytes());
                    for id in ids {
                        payload.extend(id.to_le_bytes());
                    }
                }
                cmd.host = Some((11, 0, payload));
                cmd.effect = Effect::Close(client);
            }
            10 => {
                if arg == 0 || arg > cfg.max_buffer {
                    return Err(INVALID);
                }
                let aligned = (arg as usize).next_multiple_of(16384);
                let span = self.space(aligned, cfg.shared_bytes())?;
                let id = self.alloc_id()?;
                let mut payload = Vec::new();
                for n in [span.start as u64, aligned as u64, arg] {
                    payload.extend(n.to_le_bytes());
                }
                cmd.arg0 = span.start as u64;
                cmd.arg1 = aligned as u64;
                cmd.handle = id;
                cmd.host = Some((1, id, payload));
                cmd.effect = Effect::Insert(id, client, Object::Buffer(span));
            }
            11 | 22 | 24 | 26 | 31 => {
                let r = self.get(client, object)?;
                let deletion = match (op, r) {
                    (11, Object::Buffer(_)) => Some(2),
                    (22, Object::Library(_)) => Some(4),
                    (24, Object::Function) => Some(6),
                    (26, Object::Pipeline) => Some(8),
                    (31, Object::Queue { .. }) => None,
                    _ => return Err(MISSING),
                };
                cmd.host = deletion.map(|k| (k, object, Vec::new()));
                cmd.effect = Effect::Delete(object);
            }
            21 | 23 | 25 if cfg.binary_libraries => {
                let (kind, resource, body) = match op {
                    21 => {
                        if data.is_empty() || data.len() > 32 << 20 {
                            return Err(INVALID);
                        }
                        let library_bytes: usize = self
                            .objects
                            .values()
                            .filter_map(|(_, o)| match o {
                                Object::Library(bytes) => Some(bytes),
                                _ => None,
                            })
                            .sum();
                        if library_bytes + data.len() > 64 << 20 {
                            return Err(FULL);
                        }
                        let mut body = (data.len() as u32).to_le_bytes().to_vec();
                        body.extend(data);
                        (3, Object::Library(data.len()), body)
                    }
                    23 => {
                        if !matches!(self.get(client, object)?, Object::Library(_)) || data.len() < 16 {
                            return Err(INVALID);
                        }
                        let name_len = n32(data, 0)? as usize;
                        let name = data.get(16..).and_then(|v| v.get(..name_len)).ok_or(INVALID)?;
                        if name.is_empty()
                            || name.len() > 1024
                            || name.contains(&0)
                            || std::str::from_utf8(name).is_err()
                        {
                            return Err(INVALID);
                        }
                        if n32(data, 4)? != 0 {
                            return Err(UNSUPPORTED);
                        }
                        if data.len() != (16 + name_len).next_multiple_of(8) {
                            return Err(INVALID);
                        }
                        let mut body = object.to_le_bytes().to_vec();
                        body.extend(&data[..8]);
                        body.extend(name);
                        (5, Object::Function, body)
                    }
                    _ => {
                        if !matches!(self.get(client, object)?, Object::Function) {
                            return Err(INVALID);
                        }
                        (7, Object::Pipeline, object.to_le_bytes().to_vec())
                    }
                };
                let id = self.alloc_id()?;
                cmd.host = Some((kind, id, body));
                cmd.handle = id;
                cmd.effect = Effect::Insert(id, client, resource);
            }
            30 => {
                let id = self.alloc_id()?;
                cmd.handle = id;
                cmd.effect = Effect::Insert(id, client, Object::Queue { submitted: 0 });
            }
            40 => {
                let Object::Queue { submitted } = self.get(client, object)? else {
                    return Err(MISSING);
                };
                let sequence = submitted.checked_add(1).ok_or(FULL)?;
                if arg & !3 != 0 || data.is_empty() || data.len() > 4 << 20 {
                    return Err(INVALID);
                }
                self.validate_commands(client, data)?;
                let mut body = arg.to_le_bytes().to_vec();
                body.extend((data.len() as u32).to_le_bytes());
                body.extend(data);
                cmd.host = Some((9, object, body));
                if arg & 1 == 0 {
                    cmd.arg0 = sequence;
                }
                cmd.effect = Effect::Insert(object, client, Object::Queue { submitted: sequence });
            }
            41 => {
                let Object::Queue { submitted } = self.get(client, object)? else {
                    return Err(MISSING);
                };
                if arg > *submitted {
                    return Err(INVALID);
                }
                cmd.host = Some((10, object, Vec::new()));
            }
            _ => return Err(UNSUPPORTED),
        }
        Ok(cmd)
    }

    fn validate_commands(&self, client: u32, mut data: &[u8]) -> Result<(), i32> {
        let mut count = 0;
        while !data.is_empty() {
            count += 1;
            if count > 8192 {
                return Err(INVALID);
            }
            let size = n32(data, 4)? as usize;
            if size < 8 || !size.is_multiple_of(8) {
                return Err(INVALID);
            }
            let (record, rest) = data.split_at_checked(size).ok_or(INVALID)?;
            data = rest;
            let op = u16::from_le_bytes([record[0], record[1]]);
            let require_buffer = |at| {
                if matches!(self.get(client, n64(record, at)?)?, Object::Buffer(_)) {
                    Ok(())
                } else {
                    Err(MISSING)
                }
            };
            match op {
                1 | 2 | 5 | 6 | 7 | 8 | 9 | 11 | 20 => {}
                3 => {
                    if !matches!(self.get(client, n64(record, 8)?)?, Object::Pipeline) {
                        return Err(MISSING);
                    }
                }
                4 => require_buffer(16)?,
                21 => {
                    require_buffer(8)?;
                    require_buffer(24)?;
                }
                22 => require_buffer(8)?,
                _ => return Err(UNSUPPORTED),
            }
        }
        Ok(())
    }
}
