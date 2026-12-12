mod constants;

use constants::FIELD_LIMIT;

use super::{AirError, Record};
use std::collections::BTreeMap;
use std::sync::Arc;

struct Bits<'a> {
    input: &'a [u8],
    position: usize,
    end: usize,
}
impl Bits<'_> {
    fn read(&mut self, width: u32) -> Result<u64, AirError> {
        if width > 32 || self.position + width as usize > self.end {
            return Err(AirError::Invalid);
        }
        let mut result = 0;
        let mut shift = 0;
        while shift < width {
            let offset = self.position % 8;
            let n = (8 - offset).min((width - shift) as usize);
            result |= (u64::from(self.input[self.position / 8] >> offset) & ((1 << n) - 1)) << shift;
            self.position += n;
            shift += n as u32;
        }
        Ok(result)
    }
    fn vbr(&mut self, width: u32) -> Result<u64, AirError> {
        if !(2..=32).contains(&width) {
            return Err(AirError::Invalid);
        }
        let continuation = 1 << (width - 1);
        let mut value = 0;
        for shift in (0..64).step_by((width - 1) as usize) {
            let group = self.read(width)?;
            let bits = group & (continuation - 1);
            if bits > u64::MAX >> shift {
                return Err(AirError::Invalid);
            }
            value |= bits << shift;
            if group < continuation {
                return Ok(value);
            }
        }
        Err(AirError::Invalid)
    }
    fn align(&mut self) -> Result<(), AirError> {
        self.position = self.position.next_multiple_of(32);
        if self.position > self.end {
            Err(AirError::Invalid)
        } else {
            Ok(())
        }
    }
    fn count(&mut self, width: u32, max: usize) -> Result<usize, AirError> {
        usize::try_from(self.vbr(width)?)
            .ok()
            .filter(|&v| v <= max)
            .ok_or(AirError::Limit)
    }
}

#[derive(Clone, Copy)]
enum Operand {
    Literal(u64),
    Fixed(u32),
    Vbr(u32),
    Char6,
    Array,
    Blob,
}
impl Operand {
    fn parse(bits: &mut Bits<'_>) -> Result<Self, AirError> {
        if bits.read(1)? == 1 {
            return Ok(Self::Literal(bits.vbr(8)?));
        }
        Ok(match bits.read(3)? {
            1 => Self::Fixed(bits.count(5, 32)? as u32),
            2 => Self::Vbr(bits.count(5, 32)? as u32),
            3 => Self::Array,
            4 => Self::Char6,
            5 => Self::Blob,
            _ => return Err(AirError::Invalid),
        })
    }
    fn value(self, bits: &mut Bits<'_>) -> Result<u64, AirError> {
        match self {
            Self::Literal(n) => Ok(n),
            Self::Fixed(n) => bits.read(n),
            Self::Vbr(n) => bits.vbr(n),
            Self::Char6 => Ok(u64::from(
                b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._"[bits.read(6)? as usize],
            )),
            _ => Err(AirError::Invalid),
        }
    }
}

pub(super) struct Block {
    pub id: u64,
    pub records: Vec<Record>,
    pub children: Vec<Block>,
}
impl Block {
    pub fn child(&self, id: u64) -> Result<&Self, AirError> {
        let mut found = self.children.iter().filter(|b| b.id == id);
        let block = found.next().ok_or(AirError::Invalid)?;
        if found.next().is_some() {
            return Err(AirError::Unsupported);
        }
        Ok(block)
    }
}
type Abbrev = Arc<[Operand]>;

#[derive(Default)]
struct Reader {
    globals: BTreeMap<u64, Vec<Abbrev>>,
    remaining: usize,
}
impl Reader {
    fn charge(&mut self, size: usize) -> Result<(), AirError> {
        self.remaining = self.remaining.checked_sub(size).ok_or(AirError::Limit)?;
        Ok(())
    }

    fn record(&mut self, bits: &mut Bits<'_>, form: Option<&Abbrev>) -> Result<Record, AirError> {
        let mut fields = Vec::new();
        let mut blob = Vec::new();
        let code;
        if let Some(ops) = form {
            let (first, mut rest) = ops.split_first().ok_or(AirError::Invalid)?;
            code = first.value(bits)?;
            self.charge(rest.len())?;
            while let Some((&op, tail)) = rest.split_first() {
                match op {
                    Operand::Array => {
                        let [element] = tail else { return Err(AirError::Invalid) };
                        let n = bits.count(6, FIELD_LIMIT)?;
                        self.charge(n)?;
                        for _ in 0..n {
                            fields.push(element.value(bits)?);
                        }
                        break;
                    }
                    Operand::Blob if tail.is_empty() => {
                        let n = bits.count(6, 1 << 23)?;
                        self.charge(n.div_ceil(8))?;
                        bits.align()?;
                        let start = bits.position / 8;
                        if n > (bits.end - bits.position) / 8 {
                            return Err(AirError::Invalid);
                        }
                        blob.extend(&bits.input[start..start + n]);
                        bits.position += 8 * n;
                        bits.align()?;
                    }
                    _ => fields.push(op.value(bits)?),
                }
                rest = tail;
            }
        } else {
            code = bits.vbr(6)?;
            let n = bits.count(6, FIELD_LIMIT)?;
            self.charge(n)?;
            for _ in 0..n {
                fields.push(bits.vbr(6)?);
            }
        }
        Ok(Record { code, fields, blob })
    }

    fn block(&mut self, bits: &mut Bits<'_>, id: u64, width: u32, depth: usize) -> Result<Block, AirError> {
        if depth > 12 || !(2..=32).contains(&width) {
            return Err(AirError::Invalid);
        }
        let mut selected = None;
        let mut local = self.globals.get(&id).cloned().unwrap_or_default();
        let mut result = Block {
            id,
            records: Vec::new(),
            children: Vec::new(),
        };
        self.charge(local.len() + 1)?;
        while bits.position < bits.end {
            self.charge(1)?;
            match bits.read(width)? {
                0 if depth != 0 => {
                    bits.align()?;
                    return if bits.position == bits.end {
                        Ok(result)
                    } else {
                        Err(AirError::Invalid)
                    };
                }
                1 => {
                    let child = bits.vbr(8)?;
                    let w = bits.count(4, 32)? as u32;
                    bits.align()?;
                    let words = bits.read(32)?;
                    let remaining = (bits.end - bits.position) / 32;
                    if words > remaining as u64 {
                        return Err(AirError::Invalid);
                    }
                    let outer = bits.end;
                    bits.end = bits.position + 32 * words as usize;
                    if matches!(child, 0 | 8 | 11 | 12 | 14 | 15 | 17 | 23) {
                        result.children.push(self.block(bits, child, w, depth + 1)?);
                    } else {
                        bits.position = bits.end;
                    }
                    bits.end = outer;
                }
                2 => {
                    let n = bits.count(5, 256)?;
                    self.charge(n)?;
                    let ops = (0..n).map(|_| Operand::parse(bits)).collect::<Result<Abbrev, _>>()?;
                    let target = if id == 0 {
                        self.globals.entry(selected.ok_or(AirError::Invalid)?).or_default()
                    } else {
                        &mut local
                    };
                    if target.len() >= 1024 {
                        return Err(AirError::Limit);
                    }
                    target.push(ops);
                }
                n if n >= 3 => {
                    let form = if n == 3 {
                        None
                    } else {
                        Some(local.get((n - 4) as usize).ok_or(AirError::Invalid)?)
                    };
                    let record = self.record(bits, form)?;
                    if id == 0 {
                        if record.code == 1 {
                            let [target] = record.fields.as_slice() else {
                                return Err(AirError::Invalid);
                            };
                            selected = Some(*target);
                        }
                    } else {
                        result.records.push(record);
                    }
                }
                _ => return Err(AirError::Invalid),
            }
        }
        if depth == 0 { Ok(result) } else { Err(AirError::Invalid) }
    }
}
pub(super) fn parse(bytes: &[u8]) -> Result<Block, AirError> {
    if !bytes.starts_with(b"BC\xc0\xde") || !bytes.len().is_multiple_of(4) {
        return Err(AirError::Invalid);
    }
    if bytes.len() > 8 << 20 {
        return Err(AirError::Limit);
    }
    let mut bits = Bits {
        input: bytes,
        position: 32,
        end: bytes.len() * 8,
    };
    Reader {
        remaining: 1 << 20,
        ..Default::default()
    }
    .block(&mut bits, u64::MAX, 2, 0)
}
