//! A bounded regular-expression engine for JSON Schema `pattern`.
//!
//! The accepted syntax is the ECMAScript subset JSON Schema implementations
//! agree on. Backreferences, lookaround, named groups and control escapes are
//! refused rather than approximated, because a pattern that means something
//! different here than it does elsewhere is worse than one that is rejected.
//! Lazy quantifiers parse and are then ignored: whether a match exists does
//! not depend on how greedy it was.
//!
//! A `pattern` is a search, not an anchor, so the start state is re-seeded at
//! every position in the text unless the expression says `^` itself.

use crate::unicode_letter;

mod constants;
use constants::INVALID_INDEX;

/// The ceilings that keep a hostile pattern from costing unbounded work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// How deeply groups may nest.
    pub max_depth: usize,
    /// How many parse nodes, classes, class ranges or instructions may exist.
    pub max_states: usize,
    /// The largest repeat count a quantifier may name.
    pub max_repeat: usize,
    /// How many simulation steps one match may take.
    pub max_steps: usize,
}

/// Why a pattern was refused, or why matching it stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PatternError {
    /// The text is not a pattern this engine accepts.
    #[error("the pattern is not valid, or uses a construct this engine refuses")]
    Invalid,
    /// The pattern is valid but past one of the limits.
    #[error("the pattern is past a matching limit")]
    LimitExceeded,
}

#[derive(Debug, Clone, Copy)]
struct Pair {
    left: usize,
    right: usize,
}

#[derive(Debug, Clone, Copy)]
struct RepeatSpec {
    child: usize,
    min: usize,
    max: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
struct Atom {
    node: usize,
    quantifiable: bool,
}

#[derive(Debug, Clone, Copy)]
enum Node {
    Empty,
    Literal(u32),
    Any,
    Class(usize),
    Concat(Pair),
    Alternate(Pair),
    Repeat(RepeatSpec),
    AssertStart,
    AssertEnd,
}

#[derive(Debug, Clone, Copy)]
struct Range {
    first: u32,
    last: u32,
}

fn is_ecmascript_whitespace(codepoint: u32) -> bool {
    matches!(
        codepoint,
        0x0009..=0x000D
            | 0x0020
            | 0x00A0
            | 0x1680
            | 0x2000..=0x200A
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
            | 0xFEFF
    )
}

#[derive(Debug, Clone, Copy)]
struct CharacterClass {
    range_start: usize,
    range_len: usize,
    negated: bool,
    ascii_digit: bool,
    ascii_word: bool,
    ecmascript_space: bool,
    not_ecmascript_space: bool,
    unicode_letter: bool,
}

impl CharacterClass {
    const fn opening(range_start: usize, negated: bool) -> Self {
        Self {
            range_start,
            range_len: 0,
            negated,
            ascii_digit: false,
            ascii_word: false,
            ecmascript_space: false,
            not_ecmascript_space: false,
            unicode_letter: false,
        }
    }

    fn matches(&self, ranges: &[Range], codepoint: u32) -> bool {
        let mut matched = self.unicode_letter && unicode_letter::contains(codepoint);
        matched = matched || (self.ascii_digit && is_ascii_digit(codepoint));
        matched = matched || (self.ascii_word && is_ascii_word(codepoint));
        let is_space = is_ecmascript_whitespace(codepoint);
        matched = matched || (self.ecmascript_space && is_space);
        matched = matched || (self.not_ecmascript_space && !is_space);
        for range in &ranges[self.range_start..self.range_start + self.range_len] {
            if codepoint >= range.first && codepoint <= range.last {
                matched = true;
                break;
            }
        }
        if self.negated { !matched } else { matched }
    }
}

const fn is_ascii_digit(codepoint: u32) -> bool {
    matches!(codepoint, 0x30..=0x39)
}

const fn is_ascii_word(codepoint: u32) -> bool {
    matches!(codepoint, 0x30..=0x39 | 0x41..=0x5A | 0x5F | 0x61..=0x7A)
}

struct Parser<'source> {
    source: &'source str,
    limits: Limits,
    index: usize,
    group_depth: usize,
    nodes: Vec<Node>,
    classes: Vec<CharacterClass>,
    ranges: Vec<Range>,
}

impl<'source> Parser<'source> {
    const fn new(source: &'source str, limits: Limits) -> Self {
        Self {
            source,
            limits,
            index: 0,
            group_depth: 0,
            nodes: Vec::new(),
            classes: Vec::new(),
            ranges: Vec::new(),
        }
    }

    fn bytes(&self) -> &'source [u8] {
        self.source.as_bytes()
    }

    fn parse(&mut self) -> Result<usize, PatternError> {
        let root = self.parse_alternation(None)?;
        if self.index != self.source.len() {
            return Err(PatternError::Invalid);
        }
        Ok(root)
    }

    fn parse_alternation(&mut self, terminator: Option<u8>) -> Result<usize, PatternError> {
        let mut left = self.parse_sequence(terminator)?;
        while self.peek_byte() == Some(b'|') {
            self.index += 1;
            let right = self.parse_sequence(terminator)?;
            left = self.add_node(Node::Alternate(Pair { left, right }))?;
        }
        Ok(left)
    }

    fn parse_sequence(&mut self, terminator: Option<u8>) -> Result<usize, PatternError> {
        let mut result: Option<usize> = None;
        while self.index < self.source.len() {
            let byte = self.bytes()[self.index];
            if byte == b'|' || terminator == Some(byte) {
                break;
            }
            let item = self.parse_repetition()?;
            result = Some(match result {
                Some(left) => self.add_node(Node::Concat(Pair { left, right: item }))?,
                None => item,
            });
        }
        match result {
            Some(node) => Ok(node),
            None => self.add_node(Node::Empty),
        }
    }

    fn parse_repetition(&mut self) -> Result<usize, PatternError> {
        let atom = self.parse_atom()?;
        if self.index >= self.source.len() {
            return Ok(atom.node);
        }
        if !atom.quantifiable && matches!(self.bytes()[self.index], b'*' | b'+' | b'?' | b'{') {
            return Err(PatternError::Invalid);
        }
        let min;
        let max;
        match self.bytes()[self.index] {
            b'*' => {
                self.index += 1;
                min = 0;
                max = None;
            }
            b'+' => {
                self.index += 1;
                min = 1;
                max = None;
            }
            b'?' => {
                self.index += 1;
                min = 0;
                max = Some(1);
            }
            b'{' => {
                self.index += 1;
                min = self.parse_count()?;
                if self.consume_byte(b'}') {
                    max = Some(min);
                } else {
                    if !self.consume_byte(b',') {
                        return Err(PatternError::Invalid);
                    }
                    max = if self.consume_byte(b'}') {
                        None
                    } else {
                        let upper = self.parse_count()?;
                        if !self.consume_byte(b'}') {
                            return Err(PatternError::Invalid);
                        }
                        Some(upper)
                    };
                }
            }
            _ => return Ok(atom.node),
        }
        if let Some(upper) = max
            && upper < min
        {
            return Err(PatternError::Invalid);
        }
        if min > self.limits.max_repeat || max.unwrap_or(min) > self.limits.max_repeat {
            return Err(PatternError::LimitExceeded);
        }
        // Lazy quantifiers have identical acceptance semantics.
        self.consume_byte(b'?');
        if self.index < self.source.len() && matches!(self.bytes()[self.index], b'*' | b'+' | b'?' | b'{') {
            return Err(PatternError::Invalid);
        }
        self.add_node(Node::Repeat(RepeatSpec {
            child: atom.node,
            min,
            max,
        }))
    }

    fn parse_atom(&mut self) -> Result<Atom, PatternError> {
        if self.index >= self.source.len() {
            return Err(PatternError::Invalid);
        }
        match self.bytes()[self.index] {
            b'^' => {
                self.index += 1;
                Ok(Atom {
                    node: self.add_node(Node::AssertStart)?,
                    quantifiable: false,
                })
            }
            b'$' => {
                self.index += 1;
                Ok(Atom {
                    node: self.add_node(Node::AssertEnd)?,
                    quantifiable: false,
                })
            }
            b'.' => {
                self.index += 1;
                Ok(Atom {
                    node: self.add_node(Node::Any)?,
                    quantifiable: true,
                })
            }
            b'(' => {
                self.index += 1;
                if self.peek_byte() == Some(b'?') {
                    return Err(PatternError::Invalid);
                }
                if self.group_depth >= self.limits.max_depth {
                    return Err(PatternError::LimitExceeded);
                }
                self.group_depth += 1;
                let nested = self.parse_alternation(Some(b')'));
                self.group_depth -= 1;
                let nested = nested?;
                if !self.consume_byte(b')') {
                    return Err(PatternError::Invalid);
                }
                Ok(Atom {
                    node: nested,
                    quantifiable: true,
                })
            }
            b'[' => Ok(Atom {
                node: self.parse_character_class()?,
                quantifiable: true,
            }),
            b'\\' => Ok(Atom {
                node: self.parse_escape_node()?,
                quantifiable: true,
            }),
            b')' | b']' | b'}' | b'|' | b'*' | b'+' | b'?' | b'{' => Err(PatternError::Invalid),
            _ => {
                let codepoint = self.next_codepoint()?;
                Ok(Atom {
                    node: self.add_node(Node::Literal(codepoint))?,
                    quantifiable: true,
                })
            }
        }
    }

    fn parse_escape_node(&mut self) -> Result<usize, PatternError> {
        self.index += 1;
        if self.index >= self.source.len() {
            return Err(PatternError::Invalid);
        }
        let byte = self.bytes()[self.index];
        self.index += 1;
        match byte {
            b'd' | b'D' | b'w' | b'W' | b's' | b'S' => {
                let mut class = CharacterClass::opening(self.ranges.len(), byte.is_ascii_uppercase());
                match byte.to_ascii_lowercase() {
                    b'd' => class.ascii_digit = true,
                    b'w' => class.ascii_word = true,
                    _ => class.ecmascript_space = true,
                }
                self.add_class_node(class)
            }
            b'p' | b'P' => {
                if !self.consume_byte(b'{') {
                    return Err(PatternError::Invalid);
                }
                let start = self.index;
                while self.index < self.source.len() && self.bytes()[self.index] != b'}' {
                    self.index += 1;
                }
                if !self.consume_byte(b'}') {
                    return Err(PatternError::Invalid);
                }
                let property = &self.bytes()[start..self.index - 1];
                if property != b"Letter" && property != b"L" {
                    return Err(PatternError::Invalid);
                }
                let mut class = CharacterClass::opening(self.ranges.len(), byte == b'P');
                class.unicode_letter = true;
                self.add_class_node(class)
            }
            b'n' => self.add_node(Node::Literal(u32::from(b'\n'))),
            b'r' => self.add_node(Node::Literal(u32::from(b'\r'))),
            b't' => self.add_node(Node::Literal(u32::from(b'\t'))),
            b'f' => self.add_node(Node::Literal(0x0C)),
            b'v' => self.add_node(Node::Literal(0x0B)),
            b'x' => {
                let codepoint = self.parse_hex_codepoint(2)?;
                self.add_node(Node::Literal(codepoint))
            }
            b'u' => {
                if self.consume_byte(b'{') {
                    let codepoint = self.parse_variable_hex_codepoint()?;
                    if !self.consume_byte(b'}') {
                        return Err(PatternError::Invalid);
                    }
                    return self.add_node(Node::Literal(codepoint));
                }
                let codepoint = self.parse_hex_codepoint(4)?;
                self.add_node(Node::Literal(codepoint))
            }
            b'0' => {
                if self.peek_byte().is_some_and(|next| next.is_ascii_digit()) {
                    return Err(PatternError::Invalid);
                }
                self.add_node(Node::Literal(0))
            }
            b'1'..=b'9' | b'b' | b'B' | b'c' | b'k' => Err(PatternError::Invalid),
            _ => {
                if !is_identity_escape(byte, false) {
                    return Err(PatternError::Invalid);
                }
                self.add_node(Node::Literal(u32::from(byte)))
            }
        }
    }

    fn parse_character_class(&mut self) -> Result<usize, PatternError> {
        self.index += 1;
        let negated = self.consume_byte(b'^');
        let mut class = CharacterClass::opening(self.ranges.len(), negated);
        let mut first = true;
        while self.index < self.source.len() {
            if self.bytes()[self.index] == b']' && !first {
                self.index += 1;
                class.range_len = self.ranges.len() - class.range_start;
                return self.add_class_node(class);
            }
            let left = self.parse_class_atom(&mut class)?;
            first = false;
            let Some(left) = left else {
                if self.at_range_dash() {
                    return Err(PatternError::Invalid);
                }
                continue;
            };
            if self.at_range_dash() {
                self.index += 1;
                let right = self.parse_class_atom(&mut class)?.ok_or(PatternError::Invalid)?;
                if right < left {
                    return Err(PatternError::Invalid);
                }
                self.ranges.push(Range {
                    first: left,
                    last: right,
                });
            } else {
                self.ranges.push(Range {
                    first: left,
                    last: left,
                });
            }
            if self.ranges.len() - class.range_start > self.limits.max_states {
                return Err(PatternError::LimitExceeded);
            }
        }
        Err(PatternError::Invalid)
    }

    fn at_range_dash(&self) -> bool {
        self.peek_byte() == Some(b'-') && self.index + 1 < self.source.len() && self.bytes()[self.index + 1] != b']'
    }

    fn parse_class_atom(&mut self, class: &mut CharacterClass) -> Result<Option<u32>, PatternError> {
        if self.index >= self.source.len() {
            return Err(PatternError::Invalid);
        }
        if self.bytes()[self.index] != b'\\' {
            return self.next_codepoint().map(Some);
        }
        self.index += 1;
        if self.index >= self.source.len() {
            return Err(PatternError::Invalid);
        }
        let byte = self.bytes()[self.index];
        self.index += 1;
        match byte {
            b'd' => {
                class.ascii_digit = true;
                Ok(None)
            }
            b'w' => {
                class.ascii_word = true;
                Ok(None)
            }
            b's' => {
                class.ecmascript_space = true;
                Ok(None)
            }
            b'S' => {
                class.not_ecmascript_space = true;
                Ok(None)
            }
            b'D' | b'W' | b'p' | b'P' | b'b' | b'B' | b'1'..=b'9' | b'c' | b'k' => Err(PatternError::Invalid),
            b'0' => {
                if self.peek_byte().is_some_and(|next| next.is_ascii_digit()) {
                    return Err(PatternError::Invalid);
                }
                Ok(Some(0))
            }
            b'n' => Ok(Some(u32::from(b'\n'))),
            b'r' => Ok(Some(u32::from(b'\r'))),
            b't' => Ok(Some(u32::from(b'\t'))),
            b'f' => Ok(Some(0x0C)),
            b'v' => Ok(Some(0x0B)),
            b'x' => self.parse_hex_codepoint(2).map(Some),
            b'u' => self.parse_hex_codepoint(4).map(Some),
            _ => {
                if !is_identity_escape(byte, true) {
                    return Err(PatternError::Invalid);
                }
                Ok(Some(u32::from(byte)))
            }
        }
    }

    fn add_class_node(&mut self, class: CharacterClass) -> Result<usize, PatternError> {
        if self.classes.len() >= self.limits.max_states {
            return Err(PatternError::LimitExceeded);
        }
        let index = self.classes.len();
        self.classes.push(class);
        self.add_node(Node::Class(index))
    }

    fn add_node(&mut self, node: Node) -> Result<usize, PatternError> {
        if self.nodes.len() >= self.limits.max_states {
            return Err(PatternError::LimitExceeded);
        }
        let index = self.nodes.len();
        self.nodes.push(node);
        Ok(index)
    }

    fn parse_count(&mut self) -> Result<usize, PatternError> {
        let start = self.index;
        while self.index < self.source.len() && self.bytes()[self.index].is_ascii_digit() {
            self.index += 1;
        }
        if self.index == start {
            return Err(PatternError::Invalid);
        }
        self.source[start..self.index]
            .parse::<usize>()
            .map_err(|_| PatternError::LimitExceeded)
    }

    fn parse_hex_codepoint(&mut self, digits: usize) -> Result<u32, PatternError> {
        if digits > self.source.len() - self.index {
            return Err(PatternError::Invalid);
        }
        let text = self
            .source
            .get(self.index..self.index + digits)
            .ok_or(PatternError::Invalid)?;
        let value = u32::from_str_radix(text, 16).map_err(|_| PatternError::Invalid)?;
        self.index += digits;
        if char::from_u32(value).is_none() {
            return Err(PatternError::Invalid);
        }
        Ok(value)
    }

    fn parse_variable_hex_codepoint(&mut self) -> Result<u32, PatternError> {
        let start = self.index;
        while self.index < self.source.len() && self.bytes()[self.index] != b'}' {
            self.index += 1;
        }
        if self.index == start || self.index - start > 6 {
            return Err(PatternError::Invalid);
        }
        let text = self.source.get(start..self.index).ok_or(PatternError::Invalid)?;
        let value = u32::from_str_radix(text, 16).map_err(|_| PatternError::Invalid)?;
        if char::from_u32(value).is_none() {
            return Err(PatternError::Invalid);
        }
        Ok(value)
    }

    fn next_codepoint(&mut self) -> Result<u32, PatternError> {
        let rest = self.source.get(self.index..).ok_or(PatternError::Invalid)?;
        let character = rest.chars().next().ok_or(PatternError::Invalid)?;
        self.index += character.len_utf8();
        Ok(character as u32)
    }

    fn peek_byte(&self) -> Option<u8> {
        self.bytes().get(self.index).copied()
    }

    fn consume_byte(&mut self, expected: u8) -> bool {
        if self.peek_byte() != Some(expected) {
            return false;
        }
        self.index += 1;
        true
    }
}

const fn is_identity_escape(byte: u8, in_class: bool) -> bool {
    match byte {
        b'^' | b'$' | b'\\' | b'.' | b'*' | b'+' | b'?' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'|' | b'/' => true,
        b'-' => in_class,
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Epsilon,
    Literal(u32),
    Any,
    Class(usize),
    Split,
    AssertStart,
    AssertEnd,
    Accept,
}

#[derive(Debug, Clone, Copy)]
struct Instruction {
    op: Op,
    out: usize,
    out1: usize,
}

impl Instruction {
    const fn new(op: Op) -> Self {
        Self {
            op,
            out: INVALID_INDEX,
            out1: INVALID_INDEX,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Patch {
    instruction: usize,
    second: bool,
}

struct Fragment {
    start: usize,
    outs: Vec<Patch>,
}

struct Compiler<'nodes> {
    nodes: &'nodes [Node],
    limits: Limits,
    instructions: Vec<Instruction>,
}

impl<'nodes> Compiler<'nodes> {
    const fn new(nodes: &'nodes [Node], limits: Limits) -> Self {
        Self {
            nodes,
            limits,
            instructions: Vec::new(),
        }
    }

    fn compile(&mut self, node_index: usize) -> Result<usize, PatternError> {
        let fragment = self.compile_node(node_index)?;
        let accept = self.add_instruction(Instruction::new(Op::Accept))?;
        self.patch(&fragment.outs, accept);
        Ok(fragment.start)
    }

    fn compile_node(&mut self, node_index: usize) -> Result<Fragment, PatternError> {
        match self.nodes[node_index] {
            Node::Empty => self.single(Instruction::new(Op::Epsilon)),
            Node::Literal(value) => self.single(Instruction::new(Op::Literal(value))),
            Node::Any => self.single(Instruction::new(Op::Any)),
            Node::Class(value) => self.single(Instruction::new(Op::Class(value))),
            Node::AssertStart => self.single(Instruction::new(Op::AssertStart)),
            Node::AssertEnd => self.single(Instruction::new(Op::AssertEnd)),
            Node::Concat(pair) => self.compile_concat(pair),
            Node::Alternate(pair) => self.compile_alternate(pair),
            Node::Repeat(repeat) => self.compile_repeat(repeat),
        }
    }

    fn compile_concat(&mut self, pair: Pair) -> Result<Fragment, PatternError> {
        let left = self.compile_node(pair.left)?;
        let right = self.compile_node(pair.right)?;
        Ok(self.concat(left, right))
    }

    fn compile_alternate(&mut self, pair: Pair) -> Result<Fragment, PatternError> {
        let left = self.compile_node(pair.left)?;
        let right = self.compile_node(pair.right)?;
        self.alternate(left, right)
    }

    fn compile_repeat(&mut self, repeat: RepeatSpec) -> Result<Fragment, PatternError> {
        let mut result = self.single(Instruction::new(Op::Epsilon))?;
        let mut count = 0;
        while count < repeat.min {
            let child = self.compile_node(repeat.child)?;
            result = self.concat(result, child);
            count += 1;
        }
        if let Some(maximum) = repeat.max {
            while count < maximum {
                let child = self.compile_node(repeat.child)?;
                let optional = self.optional(child)?;
                result = self.concat(result, optional);
                count += 1;
            }
        } else {
            let child = self.compile_node(repeat.child)?;
            let star = self.star(child)?;
            result = self.concat(result, star);
        }
        Ok(result)
    }

    fn concat(&mut self, left: Fragment, right: Fragment) -> Fragment {
        self.patch(&left.outs, right.start);
        Fragment {
            start: left.start,
            outs: right.outs,
        }
    }

    fn alternate(&mut self, left: Fragment, right: Fragment) -> Result<Fragment, PatternError> {
        let split = self.add_instruction(Instruction {
            op: Op::Split,
            out: left.start,
            out1: right.start,
        })?;
        let mut outs = left.outs;
        outs.extend(right.outs);
        Ok(Fragment { start: split, outs })
    }

    fn optional(&mut self, child: Fragment) -> Result<Fragment, PatternError> {
        let split = self.add_instruction(Instruction {
            op: Op::Split,
            out: child.start,
            out1: INVALID_INDEX,
        })?;
        let mut outs = child.outs;
        outs.push(Patch {
            instruction: split,
            second: true,
        });
        Ok(Fragment { start: split, outs })
    }

    fn star(&mut self, child: Fragment) -> Result<Fragment, PatternError> {
        let split = self.add_instruction(Instruction {
            op: Op::Split,
            out: child.start,
            out1: INVALID_INDEX,
        })?;
        self.patch(&child.outs, split);
        Ok(Fragment {
            start: split,
            outs: vec![Patch {
                instruction: split,
                second: true,
            }],
        })
    }

    fn single(&mut self, instruction: Instruction) -> Result<Fragment, PatternError> {
        let index = self.add_instruction(instruction)?;
        Ok(Fragment {
            start: index,
            outs: vec![Patch {
                instruction: index,
                second: false,
            }],
        })
    }

    fn add_instruction(&mut self, instruction: Instruction) -> Result<usize, PatternError> {
        if self.instructions.len() >= self.limits.max_states {
            return Err(PatternError::LimitExceeded);
        }
        let index = self.instructions.len();
        self.instructions.push(instruction);
        Ok(index)
    }

    fn patch(&mut self, patches: &[Patch], target: usize) {
        for item in patches {
            if item.second {
                self.instructions[item.instruction].out1 = target;
            } else {
                self.instructions[item.instruction].out = target;
            }
        }
    }
}

/// Compiles `source` and throws the result away.
///
/// # Errors
///
/// Returns [`PatternError::Invalid`] for a pattern this engine does not
/// accept, and [`PatternError::LimitExceeded`] for one that is past `limits`.
pub fn validate(source: &str, limits: &Limits) -> Result<(), PatternError> {
    let mut parser = Parser::new(source, *limits);
    let root = parser.parse()?;
    let mut compiler = Compiler::new(&parser.nodes, *limits);
    compiler.compile(root)?;
    Ok(())
}

/// Reports whether `text` contains a match for `source`.
///
/// `steps` is the running simulation budget. It carries across calls, so a
/// caller checking many strings against many patterns spends one budget for
/// all of them.
///
/// # Errors
///
/// Returns [`PatternError::Invalid`] for a pattern this engine does not
/// accept, and [`PatternError::LimitExceeded`] once the pattern is past
/// `limits` or the simulation has taken `max_steps` steps.
pub fn matches(source: &str, text: &str, limits: &Limits, steps: &mut usize) -> Result<bool, PatternError> {
    let mut parser = Parser::new(source, *limits);
    let root = parser.parse()?;
    let mut compiler = Compiler::new(&parser.nodes, *limits);
    let start = compiler.compile(root)?;

    let instructions = compiler.instructions;
    let mut current = vec![false; instructions.len()];
    let mut next = vec![false; instructions.len()];
    let mut scratch = Scratch {
        visited: vec![false; instructions.len()],
        stack: Vec::new(),
    };

    let mut byte_index = 0;
    loop {
        add_closure(
            &instructions,
            &mut current,
            &mut scratch,
            start,
            Position {
                byte_index,
                text_len: text.len(),
            },
            limits,
            steps,
        )?;
        if contains_accept(&instructions, &current) {
            return Ok(true);
        }
        if byte_index == text.len() {
            return Ok(false);
        }

        let rest = text.get(byte_index..).ok_or(PatternError::Invalid)?;
        let character = rest.chars().next().ok_or(PatternError::Invalid)?;
        let codepoint = character as u32;
        let next_byte_index = byte_index + character.len_utf8();
        next.fill(false);
        for index in 0..instructions.len() {
            if !current[index] {
                continue;
            }
            let instruction = instructions[index];
            let matched = match instruction.op {
                Op::Literal(value) => codepoint == value,
                Op::Any => !matches!(codepoint, 0x0A | 0x0D | 0x2028 | 0x2029),
                Op::Class(value) => parser.classes[value].matches(&parser.ranges, codepoint),
                _ => false,
            };
            if !matched {
                continue;
            }
            consume_step(limits, steps)?;
            add_closure(
                &instructions,
                &mut next,
                &mut scratch,
                instruction.out,
                Position {
                    byte_index: next_byte_index,
                    text_len: text.len(),
                },
                limits,
                steps,
            )?;
        }
        std::mem::swap(&mut current, &mut next);
        byte_index = next_byte_index;
    }
}

/// Where the simulation is, which is all the anchors need to know.
#[derive(Debug, Clone, Copy)]
struct Position {
    byte_index: usize,
    text_len: usize,
}

/// Reused across every closure walk so one match allocates once.
struct Scratch {
    visited: Vec<bool>,
    stack: Vec<usize>,
}

fn add_closure(
    instructions: &[Instruction],
    states: &mut [bool],
    scratch: &mut Scratch,
    start: usize,
    position: Position,
    limits: &Limits,
    steps: &mut usize,
) -> Result<(), PatternError> {
    if start == INVALID_INDEX {
        return Err(PatternError::Invalid);
    }
    scratch.visited.fill(false);
    scratch.stack.clear();
    scratch.stack.push(start);
    while let Some(index) = scratch.stack.pop() {
        if index == INVALID_INDEX {
            return Err(PatternError::Invalid);
        }
        if scratch.visited[index] {
            continue;
        }
        scratch.visited[index] = true;
        consume_step(limits, steps)?;
        let instruction = instructions[index];
        match instruction.op {
            Op::Epsilon => scratch.stack.push(instruction.out),
            Op::Split => {
                scratch.stack.push(instruction.out);
                scratch.stack.push(instruction.out1);
            }
            Op::AssertStart => {
                if position.byte_index == 0 {
                    scratch.stack.push(instruction.out);
                }
            }
            Op::AssertEnd => {
                if position.byte_index == position.text_len {
                    scratch.stack.push(instruction.out);
                }
            }
            _ => states[index] = true,
        }
    }
    Ok(())
}

fn contains_accept(instructions: &[Instruction], states: &[bool]) -> bool {
    states
        .iter()
        .enumerate()
        .any(|(index, live)| *live && instructions[index].op == Op::Accept)
}

fn consume_step(limits: &Limits, steps: &mut usize) -> Result<(), PatternError> {
    *steps = steps.checked_add(1).ok_or(PatternError::LimitExceeded)?;
    if *steps > limits.max_steps {
        return Err(PatternError::LimitExceeded);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
