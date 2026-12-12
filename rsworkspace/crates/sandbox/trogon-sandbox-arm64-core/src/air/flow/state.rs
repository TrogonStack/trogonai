use super::*;

impl State<'_> {
    pub(super) fn kind(&self, id: Id) -> Result<Kind> {
        self.kinds.get(id).copied().flatten().ok_or(AirError::Invalid)
    }

    fn known(&self, id: Id) -> Result<Option<Kind>> {
        self.kinds.get(id).copied().ok_or(AirError::Invalid)
    }

    fn matches_type(&self, kind: Kind, id: u64) -> Result<bool> {
        if let Kind::Pointer(binding) = kind {
            let Type::Pointer { element, space } = ty(self.types, id)? else {
                return Ok(false);
            };
            let allowed_space = match binding {
                Region::Storage(_) => {
                    self.buffer(binding)?.address_space == Some(BufferAddressSpace::try_from(*space)?)
                }
                Region::Workgroup(_) => *space == 3,
            };
            return Ok(allowed_space && plain(self.types, *element)? == scalar_kind(self.buffer(binding)?.scalar));
        }
        let target = plain(self.types, id)?;
        Ok(kind == target || (kind == Kind::Literal && matches!(target, Kind::Bool | Kind::Word | Kind::Wide)))
    }

    fn common(&self, a: Id, b: Id) -> Result<Option<Kind>> {
        let (left, right) = (self.known(a)?, self.known(b)?);
        Ok(match (left, right) {
            (Some(Kind::Literal), Some(Kind::Literal)) => Some(Kind::Word),
            (Some(Kind::Literal) | None, k) | (k, Some(Kind::Literal) | None) => k.filter(|k| *k != Kind::Literal),
            (Some(x), Some(y)) if x == y => Some(x),
            _ => return Err(AirError::Invalid),
        })
    }

    pub(super) fn infer(&mut self, graph: &Graph) -> Result<()> {
        self.kinds.resize(graph.total_values, None);
        let mut fuel = graph.total_values.saturating_mul(32).max(1024);
        loop {
            let mut pending = false;
            let mut progress = false;
            for block in &graph.blocks {
                for phi in &block.phis {
                    if self.kinds[phi.dst].is_some() {
                        continue;
                    }
                    fuel = fuel.checked_sub(1).ok_or(AirError::Limit)?;
                    let chosen = if matches!(ty(self.types, phi.ty)?, Type::Pointer { .. }) {
                        phi.incoming
                            .values()
                            .find_map(|&id| self.kinds.get(id).copied().flatten())
                    } else {
                        Some(plain(self.types, phi.ty)?)
                    };
                    self.kinds[phi.dst] = chosen;
                    pending |= chosen.is_none();
                    progress |= chosen.is_some();
                }
                for step in &block.steps {
                    let Some(dst) = step.dst else { continue };
                    if self.kinds[dst].is_some() {
                        continue;
                    }
                    fuel = fuel.checked_sub(1).ok_or(AirError::Limit)?;
                    let kind = match step.op {
                        Op::Binary(_, a, b) | Op::Select(_, a, b) => self.common(a, b)?,
                        Op::Extract(_, _) => Some(Kind::Word),
                        Op::Cast(_, _, t) | Op::Load(t, _) => Some(plain(self.types, t)?),
                        Op::Compare(_, _, _) => Some(Kind::Bool),
                        Op::Gep(_, base, _) => self.known(base)?,
                        Op::Call { signature, .. } => {
                            let Type::Function { result, .. } = ty(self.types, signature)? else {
                                return Err(AirError::Invalid);
                            };
                            Some(plain(self.types, *result)?)
                        }
                        Op::Store(_, _) | Op::Barrier { .. } => return Err(AirError::Invalid),
                    };
                    self.kinds[dst] = kind;
                    pending |= kind.is_none();
                    progress |= kind.is_some();
                }
            }
            if !pending {
                break;
            }
            if !progress {
                return Err(AirError::Invalid);
            }
        }
        for &(value, t) in &graph.forward_types {
            if !self.matches_type(self.kind(value)?, t)? {
                return Err(AirError::Invalid);
            }
        }
        Ok(())
    }

    pub(super) fn value(&self, id: Id, expected: Kind) -> Result<String> {
        let actual = self.kind(id)?;
        if actual != expected && actual != Kind::Literal {
            return Err(AirError::Invalid);
        }
        match self.initial.get(id) {
            Some(Value::Boolean(value)) if expected == Kind::Bool => Ok(value.to_string()),
            Some(Value::Boolean(_)) => Err(AirError::Invalid),
            None => Ok(format!("v{id}")),
            Some(Value::Integer(n)) => match expected {
                Kind::Bool if *n < 2 => Ok((*n != 0).to_string()),
                Kind::Word if *n <= u64::from(u32::MAX) || (*n as i32 as i64) as u64 == *n => {
                    Ok(format!("{}u", *n as u32))
                }
                Kind::Wide if *n <= u64::from(u32::MAX) => Ok(format!("{n}u")),
                _ => Err(AirError::Unsupported),
            },
            Some(Value::Float(bits)) => Ok(format!("bitcast<f32>({bits}u)")),
            Some(Value::Pointer { .. } | Value::Workgroup { .. }) => Ok("0u".into()),
            Some(Value::Coordinate(coordinate, n)) => match n {
                1 => Ok(format!("{}.x", coordinate.name())),
                2 => Ok(format!("{}.xy", coordinate.name())),
                3 => Ok(coordinate.name().into()),
                _ => Err(AirError::Unsupported),
            },
            Some(
                Value::Other
                | Value::Barrier { .. }
                | Value::Fma { .. }
                | Value::UIntToFloat { .. }
                | Value::FloatToUInt { .. }
                | Value::FastSqrt { .. }
                | Value::FastClamp { .. }
                | Value::FastCos { .. }
                | Value::FastFmin { .. }
                | Value::Undefined(_),
            ) => Err(AirError::Unsupported),
        }
    }

    fn binary(&self, code: u64, a: Id, b: Id, k: Kind) -> Result<String> {
        let x = self.value(a, k)?;
        let y = self.value(b, k)?;
        let op = match (k, code) {
            (Kind::Float | Kind::Word, 0) => "+",
            (Kind::Float | Kind::Word, 1) => "-",
            (Kind::Float | Kind::Word, 2) => "*",
            (Kind::Word, 3) | (Kind::Float, 4) => "/",
            (Kind::Word, 5) => "%",
            (Kind::Word, 4 | 6) => {
                let op = if code == 4 { "/" } else { "%" };
                return Ok(format!("bitcast<u32>(bitcast<i32>({x}) {op} bitcast<i32>({y}))"));
            }
            (Kind::Word, 7) => "<<",
            (Kind::Word, 8) => ">>",
            (Kind::Word, 9) => return Ok(format!("bitcast<u32>(bitcast<i32>({x}) >> {y})")),
            (Kind::Word, 10) => "&",
            (Kind::Word, 11) => "|",
            (Kind::Word, 12) => "^",
            (Kind::Bool, 10) => "&&",
            (Kind::Bool, 11) => "||",
            (Kind::Bool, 12) => "!=",
            _ => return Err(AirError::Unsupported),
        };
        Ok(format!("({x} {op} {y})"))
    }

    fn compare(&self, code: u64, a: Id, b: Id) -> Result<String> {
        let kind = self.common(a, b)?.ok_or(AirError::Invalid)?;
        let x = self.value(a, kind)?;
        let y = self.value(b, kind)?;
        if kind == Kind::Float {
            let nan = format!(
                "((bitcast<u32>({x}) & 2147483647u) > 2139095040u || (bitcast<u32>({y}) & 2147483647u) > 2139095040u)"
            );
            let ordered = match code {
                0 => return Ok("false".into()),
                15 => return Ok("true".into()),
                7 => return Ok(format!("!{nan}")),
                8 => return Ok(nan),
                1..=6 => true,
                9..=14 => false,
                _ => return Err(AirError::Unsupported),
            };
            let op = match if ordered { code } else { code - 8 } {
                1 => "==",
                2 => ">",
                3 => ">=",
                4 => "<",
                5 => "<=",
                _ => "!=",
            };
            return Ok(if ordered {
                format!("(!{nan} && ({x} {op} {y}))")
            } else {
                format!("({nan} || ({x} {op} {y}))")
            });
        }
        if !matches!(kind, Kind::Word | Kind::Wide | Kind::Bool) {
            return Err(AirError::Unsupported);
        }
        let op = match code {
            32 => "==",
            33 => "!=",
            34 | 38 => ">",
            35 | 39 => ">=",
            36 | 40 => "<",
            37 | 41 => "<=",
            _ => return Err(AirError::Unsupported),
        };
        if kind == Kind::Bool && code > 33 {
            return Err(AirError::Unsupported);
        }
        if kind == Kind::Word && code >= 38 {
            return Ok(format!("(bitcast<i32>({x}) {op} bitcast<i32>({y}))"));
        }
        Ok(format!("({x} {op} {y})"))
    }

    fn cast(&self, op: u64, source: Id, to: Kind) -> Result<String> {
        let from = match self.kind(source)? {
            Kind::Literal => Kind::Word,
            k => k,
        };
        let x = self.value(source, from)?;
        match (op, from, to) {
            (0, Kind::Wide, Kind::Word) | (1, Kind::Word, Kind::Wide) => Ok(x),
            (0, Kind::Wide | Kind::Word, Kind::Bool) => Ok(format!("(({x} & 1u) != 0u)")),
            (1, Kind::Bool, Kind::Word | Kind::Wide) => Ok(format!("select(0u, 1u, {x})")),
            (2, Kind::Bool, Kind::Word) => Ok(format!("select(0u, 4294967295u, {x})")),
            (3, Kind::Float, Kind::Word) => Ok(format!("u32({x})")),
            (4, Kind::Float, Kind::Word) => Ok(format!("bitcast<u32>(i32({x}))")),
            (5, Kind::Word | Kind::Wide, Kind::Float) => Ok(format!("f32({x})")),
            (6, Kind::Word, Kind::Float) => Ok(format!("f32(bitcast<i32>({x}))")),
            (11, Kind::Float, Kind::Word) => Ok(format!("bitcast<u32>({x})")),
            (11, Kind::Word, Kind::Float) => Ok(format!("bitcast<f32>({x})")),
            _ => Err(AirError::Unsupported),
        }
    }

    pub(super) fn shared_layout(&self, id: usize) -> Result<(Scalar, u32)> {
        let Some(Value::Workgroup { element, initializer }) = self.initial.get(id) else {
            return Err(AirError::Invalid);
        };
        if !matches!(self.initial.get(*initializer), Some(Value::Undefined(t)) if t == element) {
            return Err(AirError::Unsupported);
        }
        array_layout(self.types, *element)
    }

    pub(super) fn buffer(&self, region: Region) -> Result<Buffer> {
        match region {
            Region::Storage(binding) => self.buffers.get(&binding).copied().ok_or(AirError::Invalid),
            Region::Workgroup(id) => Ok(Buffer {
                scalar: self.shared_layout(id)?.0,
                read_only: false,
                address_space: None,
            }),
        }
    }

    fn pointer(&self, id: Id) -> Result<(Region, Buffer, String)> {
        let k = self.kind(id)?;
        let Kind::Pointer(binding) = k else {
            return Err(AirError::Invalid);
        };
        let info = self.buffer(binding)?;
        Ok((binding, info, self.value(id, k)?))
    }

    pub(super) fn step(&self, step: &Step, out: &mut String) -> Result<()> {
        if let Op::Barrier {
            signature,
            callee,
            arguments,
        } = step.op
        {
            if !matches!(self.initial.get(callee), Some(Value::Barrier { signature: declared }) if *declared == signature)
                || !matches!(ty(self.types, signature)?, Type::Function { result, params }
                    if matches!(ty(self.types, *result)?, Type::Void) && params.len() == 3
                    && params.iter().all(|&p| matches!(ty(self.types, p), Ok(Type::Int(32)))))
                || !arguments
                    .into_iter()
                    .zip([2, 5, 1])
                    .all(|(id, value)| matches!(self.initial.get(id), Some(Value::Integer(n)) if *n == value))
            {
                return Err(AirError::Unsupported);
            }
            out.push_str("workgroupBarrier();\n");
            return Ok(());
        }
        if let Op::Store(pointer, src) = step.op {
            let (binding, buffer, index) = self.pointer(pointer)?;
            if buffer.read_only {
                return Err(AirError::Invalid);
            }
            let x = self.value(src, scalar_kind(buffer.scalar))?;
            let value = if matches!(buffer.scalar, Scalar::I32) {
                format!("bitcast<i32>({x})")
            } else {
                x
            };
            writeln!(out, "{binding}[{index}] = {value};").map_err(write_failed)?;
            return Ok(());
        }
        let dst = step.dst.ok_or(AirError::Invalid)?;
        let k = self.kind(dst)?;
        let value = match step.op {
            Op::Call {
                signature,
                callee,
                ref arguments,
            } => self.call(signature, callee, arguments)?,
            Op::Binary(code, a, b) => self.binary(code, a, b, k)?,
            Op::Compare(code, a, b) => self.compare(code, a, b)?,
            Op::Cast(code, source, _) => self.cast(code, source, k)?,
            Op::Select(test, a, b) => {
                let test = self.value(test, Kind::Bool)?;
                format!("select({}, {}, {test})", self.value(b, k)?, self.value(a, k)?)
            }
            Op::Extract(vector, lane) => {
                let kind = self.kind(vector)?;
                let Kind::Grid(width) = kind else {
                    return Err(AirError::Unsupported);
                };
                let lane_kind = self.kind(lane)?;
                if !matches!(lane_kind, Kind::Literal | Kind::Wide | Kind::Word) {
                    return Err(AirError::Invalid);
                }
                if let Some(Value::Integer(n)) = self.initial.get(lane)
                    && *n >= u64::from(width)
                {
                    return Err(AirError::Invalid);
                }
                let index = self.value(
                    lane,
                    if lane_kind == Kind::Wide {
                        Kind::Wide
                    } else {
                        Kind::Word
                    },
                )?;
                format!("{}[{index}]", self.value(vector, kind)?)
            }
            Op::Gep(mut element, p, ref indices) => {
                let (region, buffer, mut offset) = self.pointer(p)?;
                if matches!(region, Region::Storage(_))
                    && (indices.len() != 1 || plain(self.types, element)? != scalar_kind(buffer.scalar))
                {
                    return Err(AirError::Unsupported);
                }
                if let Some(Value::Workgroup { element: root, .. }) = self.initial.get(p)
                    && *root != element
                {
                    return Err(AirError::Invalid);
                }
                for (position, &index) in indices.iter().enumerate() {
                    if position != 0 {
                        let Type::Array { element: inner, .. } = ty(self.types, element)? else {
                            return Err(AirError::Unsupported);
                        };
                        element = *inner;
                    }
                    let (scalar, stride) = array_layout(self.types, element)?;
                    if scalar_kind(scalar) != scalar_kind(buffer.scalar) {
                        return Err(AirError::Invalid);
                    }
                    let kind = match self.kind(index)? {
                        Kind::Wide => Kind::Wide,
                        Kind::Literal | Kind::Word => Kind::Word,
                        _ => return Err(AirError::Unsupported),
                    };
                    let index = self.value(index, kind)?;
                    offset = if stride == 1 {
                        format!("({offset} + {index})")
                    } else {
                        format!("({offset} + {index} * {stride}u)")
                    };
                }
                offset
            }
            Op::Load(_, p) => {
                let (binding, buffer, idx) = self.pointer(p)?;
                if k != scalar_kind(buffer.scalar) {
                    return Err(AirError::Invalid);
                }
                let x = format!("{binding}[{idx}]");
                if matches!(buffer.scalar, Scalar::I32) {
                    format!("bitcast<u32>({x})")
                } else {
                    x
                }
            }
            Op::Store(_, _) | Op::Barrier { .. } => return Err(AirError::Invalid),
        };
        writeln!(out, "v{dst} = {value};").map_err(write_failed)?;
        Ok(())
    }

    fn call(&self, signature: u64, callee: Id, arguments: &[Id]) -> Result<String> {
        let Type::Function { result, params } = ty(self.types, signature)? else {
            return Err(AirError::Invalid);
        };
        if params.len() != arguments.len() {
            return Err(AirError::Invalid);
        }
        for (&argument, &parameter) in arguments.iter().zip(params) {
            if !self.matches_type(self.kind(argument)?, parameter)? {
                return Err(AirError::Invalid);
            }
        }
        match self.initial.get(callee) {
            Some(Value::Fma { signature: declared }) if *declared == signature => {
                if !matches!(ty(self.types, *result)?, Type::Float)
                    || params.len() != 3
                    || params.iter().any(|&id| !matches!(ty(self.types, id), Ok(Type::Float)))
                {
                    return Err(AirError::Invalid);
                }
                Ok(format!(
                    "air_exact_fma_f32({}, {}, {})",
                    self.value(arguments[0], Kind::Float)?,
                    self.value(arguments[1], Kind::Float)?,
                    self.value(arguments[2], Kind::Float)?
                ))
            }
            Some(Value::UIntToFloat { signature: declared }) if *declared == signature => {
                if !matches!(ty(self.types, *result)?, Type::Float)
                    || params.len() != 1
                    || !matches!(ty(self.types, params[0])?, Type::Int(32))
                {
                    return Err(AirError::Invalid);
                }
                Ok(format!(
                    "air_exact_u32_to_f32({})",
                    self.value(arguments[0], Kind::Word)?
                ))
            }
            Some(Value::FloatToUInt { signature: declared }) if *declared == signature => {
                if !matches!(ty(self.types, *result)?, Type::Int(32))
                    || params.len() != 1
                    || !matches!(ty(self.types, params[0])?, Type::Float)
                {
                    return Err(AirError::Invalid);
                }
                Ok(format!(
                    "air_exact_f32_to_u32({})",
                    self.value(arguments[0], Kind::Float)?
                ))
            }
            Some(Value::FastSqrt { signature: declared }) if *declared == signature => {
                if !matches!(ty(self.types, *result)?, Type::Float)
                    || params.len() != 1
                    || !matches!(ty(self.types, params[0])?, Type::Float)
                {
                    return Err(AirError::Invalid);
                }
                Ok(format!("air_fast_sqrt_f32({})", self.value(arguments[0], Kind::Float)?))
            }
            Some(Value::FastCos { signature: declared }) if *declared == signature => {
                if !matches!(ty(self.types, *result)?, Type::Float)
                    || params.len() != 1
                    || !matches!(ty(self.types, params[0])?, Type::Float)
                {
                    return Err(AirError::Invalid);
                }
                Ok(format!("air_fast_cos_f32({})", self.value(arguments[0], Kind::Float)?))
            }
            Some(Value::FastFmin { signature: declared }) if *declared == signature => {
                if !matches!(ty(self.types, *result)?, Type::Float)
                    || params.len() != 2
                    || params.iter().any(|&id| !matches!(ty(self.types, id), Ok(Type::Float)))
                {
                    return Err(AirError::Invalid);
                }
                Ok(format!(
                    "air_fast_fmin_f32({}, {})",
                    self.value(arguments[0], Kind::Float)?,
                    self.value(arguments[1], Kind::Float)?
                ))
            }
            Some(Value::FastClamp { signature: declared }) if *declared == signature => {
                if !matches!(ty(self.types, *result)?, Type::Float)
                    || params.len() != 3
                    || params.iter().any(|&id| !matches!(ty(self.types, id), Ok(Type::Float)))
                {
                    return Err(AirError::Invalid);
                }
                Ok(format!(
                    "air_fast_clamp_f32({}, {}, {})",
                    self.value(arguments[0], Kind::Float)?,
                    self.value(arguments[1], Kind::Float)?,
                    self.value(arguments[2], Kind::Float)?
                ))
            }
            Some(
                Value::Fma { .. }
                | Value::UIntToFloat { .. }
                | Value::FloatToUInt { .. }
                | Value::FastSqrt { .. }
                | Value::FastCos { .. }
                | Value::FastFmin { .. }
                | Value::FastClamp { .. },
            ) => Err(AirError::Invalid),
            _ => Err(AirError::Unsupported),
        }
    }

    fn phi_copies(&self, graph: &Graph, from: usize, to: usize, out: &mut String) -> Result<()> {
        let phis = &graph.blocks[to].phis;
        // Materialize all incoming values before changing any destination. Loop-carried swaps depend on it.
        for phi in phis {
            let source = *phi.incoming.get(&from).ok_or(AirError::Invalid)?;
            let kind = self.kind(phi.dst)?;
            if !self.matches_type(kind, phi.ty)? {
                return Err(AirError::Invalid);
            }
            let value = self.value(source, kind)?;
            writeln!(out, "let edge{} = {value};", phi.dst).map_err(write_failed)?;
        }
        for phi in phis {
            writeln!(out, "v{} = edge{};", phi.dst, phi.dst).map_err(write_failed)?;
        }
        Ok(())
    }

    pub(super) fn edge(&self, graph: &Graph, from: usize, to: usize, out: &mut String) -> Result<()> {
        self.phi_copies(graph, from, to, out)?;
        writeln!(out, "block_id = {to}u;\ncontinue;").map_err(write_failed)?;
        Ok(())
    }

    pub(super) fn triangle(&self, graph: &Graph, entry: usize, triangle: &Triangle, out: &mut String) -> Result<()> {
        let Some(Exit::Branch { test, .. }) = graph.blocks[entry].exit else {
            return Err(AirError::Invalid);
        };
        writeln!(out, "if ({}) {{", self.value(test, Kind::Bool)?).map_err(write_failed)?;
        for side in [TriangleArm::Yes, TriangleArm::No] {
            if side == TriangleArm::No {
                out.push_str("} else {\n");
            }
            if side == triangle.through() {
                self.phi_copies(graph, entry, triangle.arm(), out)?;
                for step in &graph.blocks[triangle.arm()].steps {
                    self.step(step, out)?;
                }
                self.phi_copies(graph, triangle.arm(), triangle.join(), out)?;
            } else {
                self.phi_copies(graph, entry, triangle.join(), out)?;
            }
        }
        writeln!(out, "}}\nblock_id = {}u;\ncontinue;", triangle.join()).map_err(write_failed)?;
        Ok(())
    }
}
