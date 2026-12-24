use std::collections::BTreeMap;

use anyhow::Result;
use board_domain::thread::Block;
use serde_json::Value;

use super::{BoardSchemas, parse_id, value};

#[derive(Debug, thiserror::Error)]
pub enum SchemaBlockError {
    #[error("schema blocks need a closed fence and a name@version")]
    InvalidFence,
    #[error("schema block must hold a JSON object")]
    InvalidData,
    #[error("schema block does not match its definition")]
    Mismatch,
    #[error("block schema not found")]
    NotFound,
}

#[derive(Default)]
pub struct BlockReader {
    definitions: BTreeMap<String, Value>,
}

impl BlockReader {
    pub fn read(&self, markdown: &str) -> Vec<Block> {
        parse_blocks(markdown)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|block| self.check(block).is_ok())
            .collect()
    }

    fn check(&self, block: &Block) -> Result<(), SchemaBlockError> {
        let schema = self.definitions.get(&block.schema).ok_or(SchemaBlockError::NotFound)?;
        serde_json::from_str(&block.data_json)
            .ok()
            .is_some_and(|data| value::valid(schema, &data))
            .then_some(())
            .ok_or(SchemaBlockError::Mismatch)
    }
}

impl BoardSchemas {
    pub async fn block_reader(&self, board: &str) -> Result<BlockReader> {
        let definitions = self
            .list(board)
            .await?
            .into_iter()
            .map(|schema| (schema.id(), schema.definition.schema))
            .collect();
        Ok(BlockReader { definitions })
    }

    pub async fn check_markdown(&self, board: &str, markdown: &str) -> Result<()> {
        let reader = tokio::sync::OnceCell::new();
        for block in parse_blocks(markdown) {
            let block = block?;
            reader
                .get_or_try_init(|| self.block_reader(board))
                .await?
                .check(&block)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Fence<'a> {
    marker: u8,
    count: usize,
    info: &'a str,
}

impl<'a> Fence<'a> {
    fn on(line: &'a str) -> Option<Self> {
        let left = indent(line)?;
        let marker = *left.as_bytes().first()?;
        if !matches!(marker, b'\x60' | b'~') {
            return None;
        }
        let count = left.bytes().take_while(|byte| *byte == marker).count();
        (count >= 3).then(|| Self {
            marker,
            count,
            info: &left[count..],
        })
    }

    fn opens(line: &'a str) -> Option<Self> {
        Self::on(line).filter(|fence| fence.marker != b'\x60' || !fence.info.contains('\x60'))
    }

    fn closes(self, line: &'a str) -> bool {
        Self::on(line).is_some_and(|other| {
            other.marker == self.marker
                && other.count >= self.count
                && other.info.bytes().all(|byte| matches!(byte, b' ' | b'\t'))
        })
    }

    fn schema(self) -> Option<&'a str> {
        let info = self.info.trim().strip_prefix("json#")?;
        Some(info.split_once(char::is_whitespace).map_or(info, |(id, _)| id))
    }
}

#[derive(Clone, Copy)]
enum Container {
    Quote,
    Item(usize),
}

#[derive(Default)]
struct Context<'a> {
    container: Option<Container>,
    fence: Option<Fence<'a>>,
    paragraph: bool,
}

impl<'a> Context<'a> {
    fn inner_line(&mut self, line: &'a str) -> Option<&'a str> {
        if let Some(inner) = quote(line) {
            if !matches!(self.container, Some(Container::Quote)) {
                self.fence = None;
            }
            self.container = Some(Container::Quote);
            return Some(inner);
        }
        if let Some(Container::Item(columns)) = self.container {
            let whitespace = line.len() - line.trim_start().len();
            if line.trim().is_empty() || whitespace >= columns {
                return Some(line.get(columns..).unwrap_or(""));
            }
        }
        if self.container.is_some() && self.paragraph && self.fence.is_none() && plain(line) {
            return Some(line);
        }

        self.fence = None;
        self.container = item_indent(line).map(Container::Item);
        match self.container {
            Some(Container::Item(columns)) => Some(line.get(columns..).unwrap_or("")),
            _ => None,
        }
    }
}

fn indent(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(' ');
    (line.len() - rest.len() <= 3).then_some(rest)
}

fn quote(line: &str) -> Option<&str> {
    let rest = indent(line)?.strip_prefix('>')?;
    Some(rest.strip_prefix([' ', '\t']).unwrap_or(rest))
}

fn item_indent(line: &str) -> Option<usize> {
    let rest = indent(line)?;
    let marker = match rest.as_bytes().first()? {
        b'-' | b'+' | b'*' => 1,
        b'0'..=b'9' => {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 9 || !matches!(rest.as_bytes().get(digits), Some(b'.' | b')')) {
                return None;
            }
            digits + 1
        }
        _ => return None,
    };
    let gap = match rest.as_bytes().get(marker) {
        None | Some(b'\t') => 1,
        Some(b' ') => rest[marker..].bytes().take(4).take_while(|byte| *byte == b' ').count(),
        _ => return None,
    };
    Some(line.len() - rest.len() + marker + gap)
}

fn plain(line: &str) -> bool {
    !line.trim().is_empty()
        && Fence::opens(line).is_none()
        && quote(line).is_none()
        && item_indent(line).is_none()
        && !indent(line).is_some_and(interrupts_paragraph)
}

fn interrupts_paragraph(line: &str) -> bool {
    if line.starts_with('<') {
        return true;
    }
    let headings = line.bytes().take_while(|byte| *byte == b'#').count();
    if (1..=6).contains(&headings) && matches!(line.as_bytes().get(headings), None | Some(b' ' | b'\t')) {
        return true;
    }
    let Some(marker @ (b'-' | b'*' | b'_')) = line.bytes().next() else {
        return false;
    };
    let mut markers = 0;
    line.bytes().all(|byte| {
        markers += usize::from(byte == marker);
        byte == marker || matches!(byte, b' ' | b'\t')
    }) && markers >= 3
}

fn parse_blocks(text: &str) -> Vec<Result<Block, SchemaBlockError>> {
    let mut blocks = Vec::new();
    if !text.contains("json#") {
        return blocks;
    }
    let mut position = 0;
    let mut top: Option<(Fence<'_>, usize)> = None;
    let mut context = Context::default();
    for raw_line in text.split_inclusive('\n') {
        let start = position;
        position += raw_line.len();
        let line = raw_line.strip_suffix('\n').unwrap_or(raw_line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some((fence, data_start)) = top {
            if fence.closes(line) {
                if let Some(id) = fence.schema() {
                    blocks.push(read_block(id, &text[data_start..start]));
                }
                top = None;
            }
            continue;
        }

        match context.inner_line(line) {
            Some(inner) => {
                context.fence = match context.fence {
                    Some(fence) => (!fence.closes(inner)).then_some(fence),
                    None => Fence::opens(inner),
                };
                context.paragraph = context.fence.is_none() && plain(inner);
            }
            None => {
                top = Fence::opens(line).map(|fence| (fence, position));
                context.paragraph = false;
            }
        }
    }
    if top.is_some_and(|(fence, _)| fence.schema().is_some()) {
        blocks.push(Err(SchemaBlockError::InvalidFence));
    }
    blocks
}

fn read_block(id: &str, json: &str) -> Result<Block, SchemaBlockError> {
    if parse_id(id).is_none() {
        return Err(SchemaBlockError::InvalidFence);
    }
    let data = serde_json::from_str::<Value>(json).map_err(|_| SchemaBlockError::InvalidData)?;
    if !data.is_object() {
        return Err(SchemaBlockError::InvalidData);
    }
    Ok(Block {
        schema: id.to_owned(),
        data_json: json.to_owned(),
    })
}
