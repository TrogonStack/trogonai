mod graph;
mod shader_binding;
mod shader_envelope;
mod state;
mod triangle;
mod triangle_arm;

use super::{
    AirError, Block, Scalar,
    buffer_address_space::BufferAddressSpace,
    constants,
    ir::{Type, Value},
    metadata::Argument,
};
use shader_binding::ShaderBinding;
use shader_envelope::ShaderEnvelope;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use triangle::Triangle;
use triangle_arm::TriangleArm;

type Id = usize;
type Result<T> = std::result::Result<T, AirError>;

fn write_failed(_: std::fmt::Error) -> AirError {
    AirError::Limit
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Region {
    Storage(u32),
    Workgroup(usize),
}

impl std::fmt::Display for Region {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Storage(binding) => write!(f, "buf{binding}"),
            Self::Workgroup(id) => write!(f, "shared{id}"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Literal,
    Bool,
    Word,
    Float,
    Wide,
    Grid(u8),
    Pointer(Region),
}

impl Kind {
    fn wgsl(self) -> Result<&'static str> {
        match self {
            Self::Bool => Ok("bool"),
            Self::Word | Self::Wide | Self::Pointer(_) => Ok("u32"),
            Self::Float => Ok("f32"),
            Self::Grid(2) => Ok("vec2<u32>"),
            Self::Grid(3) => Ok("vec3<u32>"),
            _ => Err(AirError::Unsupported),
        }
    }
}

#[derive(Clone, Copy)]
struct Buffer {
    scalar: Scalar,
    read_only: bool,
    address_space: Option<BufferAddressSpace>,
}

enum Op {
    Binary(u64, Id, Id),
    Cast(u64, Id, u64),
    Extract(Id, Id),
    Compare(u64, Id, Id),
    Select(Id, Id, Id),
    Gep(u64, Id, Vec<Id>),
    Barrier {
        signature: u64,
        callee: Id,
        arguments: [Id; 3],
    },
    Call {
        signature: u64,
        callee: Id,
        arguments: Vec<Id>,
    },
    Load(u64, Id),
    Store(Id, Id),
}

struct Step {
    dst: Option<Id>,
    op: Op,
}

struct Phi {
    dst: Id,
    ty: u64,
    incoming: BTreeMap<usize, Id>,
}

enum Exit {
    Return,
    Jump(usize),
    Branch { yes: usize, no: usize, test: Id },
}

#[derive(Default)]
struct BasicBlock {
    phis: Vec<Phi>,
    steps: Vec<Step>,
    exit: Option<Exit>,
}

struct Graph {
    blocks: Vec<BasicBlock>,
    total_values: usize,
    forward_types: Vec<(Id, u64)>,
}

fn number(v: u64) -> Result<usize> {
    usize::try_from(v).map_err(|_| AirError::Limit)
}

fn ty(types: &[Type], id: u64) -> Result<&Type> {
    types.get(number(id)?).ok_or(AirError::Invalid)
}

fn plain(types: &[Type], id: u64) -> Result<Kind> {
    match ty(types, id)? {
        Type::Int(1) => Ok(Kind::Bool),
        Type::Int(32) => Ok(Kind::Word),
        Type::Int(64) => Ok(Kind::Wide),
        Type::Float => Ok(Kind::Float),
        Type::Vector {
            lanes: lanes @ (2 | 3),
            element,
        } if matches!(ty(types, *element)?, Type::Int(32)) => Ok(Kind::Grid(*lanes as u8)),
        _ => Err(AirError::Unsupported),
    }
}

fn array_layout(types: &[Type], mut element: u64) -> Result<(Scalar, u32)> {
    let mut length = 1u32;
    for _ in 0..=16 {
        match ty(types, element)? {
            Type::Float => return Ok((Scalar::F32, length)),
            Type::Int(32) => return Ok((Scalar::U32, length)),
            Type::Array {
                length: count,
                element: inner,
            } if *count > 0 => {
                length = length
                    .checked_mul(u32::try_from(*count).map_err(|_| AirError::Limit)?)
                    .ok_or(AirError::Limit)?;
                element = *inner;
            }
            _ => return Err(AirError::Unsupported),
        }
    }
    Err(AirError::Limit)
}

fn scalar_kind(s: Scalar) -> Kind {
    match s {
        Scalar::U32 | Scalar::I32 => Kind::Word,
        Scalar::F32 => Kind::Float,
    }
}

fn scalar_name(s: Scalar) -> &'static str {
    match s {
        Scalar::U32 => "u32",
        Scalar::I32 => "i32",
        Scalar::F32 => "f32",
    }
}

struct State<'a> {
    types: &'a [Type],
    buffers: BTreeMap<u32, Buffer>,
    initial: Vec<Value>,
    kinds: Vec<Option<Kind>>,
}

pub(super) fn emit(
    types: &[Type],
    args: &[Argument],
    params: &[u64],
    mut values: Vec<Value>,
    body: &Block,
    group: [u32; 3],
) -> Result<Vec<u8>> {
    if args.len() != params.len() || group.contains(&0) {
        return Err(AirError::Invalid);
    }
    let mut buffers = BTreeMap::new();
    for (arg, &t) in args.iter().zip(params) {
        values.push(match *arg {
            Argument::Buffer {
                binding,
                read_only,
                scalar,
                address_space,
            } => {
                let Type::Pointer { element, space } = ty(types, t)? else {
                    return Err(AirError::Invalid);
                };
                let pointer_space = BufferAddressSpace::try_from(*space)?;
                if (pointer_space == BufferAddressSpace::Constant && !read_only)
                    || address_space.is_some_and(|declared| declared != pointer_space)
                    || plain(types, *element)? != scalar_kind(scalar)
                {
                    return Err(AirError::Invalid);
                }
                if buffers
                    .insert(
                        binding,
                        Buffer {
                            scalar,
                            read_only,
                            address_space: Some(pointer_space),
                        },
                    )
                    .is_some()
                {
                    return Err(AirError::Invalid);
                }
                Value::Pointer { binding }
            }
            Argument::Position { coordinate, lanes } => {
                if plain(types, t)? != (if lanes == 1 { Kind::Word } else { Kind::Grid(lanes) }) {
                    return Err(AirError::Invalid);
                }
                Value::Coordinate(coordinate, lanes)
            }
        });
    }
    for child in &body.children {
        if child.id == 11 {
            constants(child, types, &mut values)?;
        }
    }
    let first = values.len();
    let kinds = values
        .iter()
        .enumerate()
        .map(|(id, value)| match value {
            Value::Other
            | Value::Barrier { .. }
            | Value::Fma { .. }
            | Value::UIntToFloat { .. }
            | Value::FloatToUInt { .. }
            | Value::FastSqrt { .. }
            | Value::FastClamp { .. }
            | Value::FastCos { .. }
            | Value::FastFmin { .. }
            | Value::Undefined(_) => None,
            Value::Workgroup { .. } => Some(Kind::Pointer(Region::Workgroup(id))),
            Value::Integer(_) => Some(Kind::Literal),
            Value::Boolean(_) => Some(Kind::Bool),
            Value::Float(_) => Some(Kind::Float),
            Value::Pointer { binding, .. } => Some(Kind::Pointer(Region::Storage(*binding))),
            Value::Coordinate(_, 1) => Some(Kind::Word),
            Value::Coordinate(_, n) => Some(Kind::Grid(*n)),
        })
        .collect();
    let mut state = State {
        types,
        buffers,
        initial: values,
        kinds,
    };
    let graph = Graph::read(types, body, first)?;
    graph.verify_edges(first)?;
    state.infer(&graph)?;
    let triangles = graph.triangles()?;
    graph.verify_barrier_control(&state, &triangles)?;
    let mut used_bindings = BTreeSet::new();
    for step in graph.blocks.iter().flat_map(|block| &block.steps) {
        if let Op::Load(_, ptr) | Op::Store(ptr, _) = step.op {
            let Kind::Pointer(binding) = state.kind(ptr)? else {
                return Err(AirError::Invalid);
            };
            used_bindings.insert(binding);
        }
    }
    let mut out = String::new();
    if graph
        .blocks
        .iter()
        .flat_map(|block| &block.steps)
        .any(|step| matches!(step.op, Op::Call { .. }))
    {
        out.push_str(include_str!("float_intrinsics.wgsl"));
        out.push('\n');
    }
    let mut bindings = Vec::new();
    for (&binding, buffer) in &state.buffers {
        if !used_bindings.contains(&Region::Storage(binding)) {
            continue;
        }
        let access = if buffer.read_only { "read" } else { "read_write" };
        let scalar = scalar_name(buffer.scalar);
        writeln!(
            out,
            "@group(0) @binding({binding}) var<storage, {access}> buf{binding}: array<{scalar}>;"
        )
        .map_err(write_failed)?;
        bindings.push(ShaderBinding {
            group: 0,
            binding,
            read_only: buffer.read_only,
        });
    }
    let mut shared_words = 0u32;
    for region in &used_bindings {
        if let Region::Workgroup(id) = *region {
            let (scalar, length) = state.shared_layout(id)?;
            shared_words = shared_words.checked_add(length).ok_or(AirError::Limit)?;
            if shared_words > 16384 {
                return Err(AirError::Limit);
            }
            writeln!(
                out,
                "var<workgroup> {region}: array<{}, {length}>;",
                scalar_name(scalar)
            )
            .map_err(write_failed)?;
        }
    }
    let [x, y, z] = group;
    writeln!(
        out,
        "@compute @workgroup_size({x}, {y}, {z}) fn main(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>, @builtin(workgroup_id) wid: vec3<u32>) {{"
    )
    .map_err(write_failed)?;
    for id in first..graph.total_values {
        writeln!(out, "var v{id}: {};", state.kind(id)?.wgsl()?).map_err(write_failed)?;
    }
    out.push_str("var block_id = 0u;\nloop {\nswitch block_id {\n");
    let absorbed = triangles.values().map(Triangle::arm).collect::<BTreeSet<_>>();
    for (id, block) in graph.blocks.iter().enumerate() {
        if absorbed.contains(&id) {
            continue;
        }
        writeln!(out, "case {id}u: {{").map_err(write_failed)?;
        for step in &block.steps {
            state.step(step, &mut out)?;
        }
        match block.exit.as_ref().ok_or(AirError::Invalid)? {
            Exit::Return => out.push_str("return;\n"),
            Exit::Jump(to) => state.edge(&graph, id, *to, &mut out)?,
            Exit::Branch { yes, no, test } => {
                if let Some(triangle) = triangles.get(&id) {
                    state.triangle(&graph, id, triangle, &mut out)?;
                } else {
                    writeln!(out, "if ({}) {{", state.value(*test, Kind::Bool)?).map_err(write_failed)?;
                    state.edge(&graph, id, *yes, &mut out)?;
                    out.push_str("} else {\n");
                    state.edge(&graph, id, *no, &mut out)?;
                    out.push_str("}\n");
                }
            }
        }
        out.push_str("}\n");
        if out.len() > 4 * 1024 * 1024 {
            return Err(AirError::Limit);
        }
    }
    out.push_str("default: { return; }\n}\n}\n}\n");
    serde_json::to_vec(&ShaderEnvelope {
        wgsl: out,
        entry_point: "main",
        bindings,
    })
    .map_err(|_| AirError::Invalid)
}

#[cfg(test)]
mod tests;
