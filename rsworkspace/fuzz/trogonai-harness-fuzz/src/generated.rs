use arbitrary::Arbitrary;

const PIECES: &[&str] = &[
    "a",
    "Z",
    " ",
    "\"",
    "\\",
    "\n",
    "\r",
    "\t",
    "\0",
    "\u{8}",
    "\u{1f}",
    "\u{7f}",
    "/",
    "{",
    "]",
    "\u{e9}",
    "\u{754c}",
    "\u{1f600}",
    "\u{2028}",
];

#[derive(Debug, Clone, Arbitrary)]
pub struct Text(pub(crate) Vec<u8>);

impl Text {
    pub fn render(&self) -> String {
        self.0
            .iter()
            .take(13)
            .map(|index| PIECES[usize::from(*index) % PIECES.len()])
            .collect()
    }
}

pub fn json_string(text: &str, ascii_only: bool) -> String {
    let mut out = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if control < ' ' => out.push_str(&format!("\\u{:04x}", u32::from(control))),
            wide if ascii_only && !wide.is_ascii() => {
                let mut units = [0u16; 2];
                for unit in wide.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            plain => out.push(plain),
        }
    }
    out.push('"');
    out
}

pub fn cut_at_character_boundaries<'a>(text: &'a str, cuts: &[u8]) -> Vec<&'a str> {
    let mut positions: Vec<usize> = cuts
        .iter()
        .take(9)
        .map(|cut| {
            let mut position = usize::from(*cut) % (text.len() + 1);
            while !text.is_char_boundary(position) {
                position -= 1;
            }
            position
        })
        .collect();
    positions.sort_unstable();
    let mut pieces = Vec::new();
    let mut start = 0;
    for position in positions {
        if position > start {
            pieces.push(&text[start..position]);
            start = position;
        }
    }
    if start < text.len() {
        pieces.push(&text[start..]);
    }
    pieces
}
