use super::*;

struct Operands<'a> {
    values: std::slice::Iter<'a, u64>,
    next: u32,
}

impl Operands<'_> {
    fn field(&mut self) -> Result<u64> {
        self.values.next().copied().ok_or(AirError::Invalid)
    }
    fn finish(&self) -> Result<()> {
        if self.values.len() == 0 {
            Ok(())
        } else {
            Err(AirError::Invalid)
        }
    }
    fn value(&mut self) -> Result<Id> {
        let delta = u32::try_from(self.field()?).map_err(|_| AirError::Invalid)?;
        Ok(self.next.wrapping_sub(delta) as usize)
    }
    fn typed(&mut self, forward: &mut Vec<(Id, u64)>) -> Result<Id> {
        let id = self.value()?;
        if id >= self.next as usize {
            forward.push((id, self.field()?));
        }
        Ok(id)
    }
    fn flags(&mut self) -> Result<()> {
        if self.values.len() == 1 {
            self.field()?;
        }
        self.finish()
    }
    fn memory_order(&mut self) -> Result<()> {
        let alignment = self.field()?;
        let volatile = self.field()?;
        if alignment > 64 || volatile != 0 {
            return Err(AirError::Unsupported);
        }
        self.finish()
    }
}

fn label(v: u64, count: usize) -> Result<usize> {
    let label = number(v)?;
    if label >= count {
        return Err(AirError::Invalid);
    }
    Ok(label)
}

fn phi_value(next: u32, rotated: u64) -> Result<Id> {
    let magnitude = i128::from(rotated >> 1);
    let delta = if rotated == 1 {
        i128::from(i64::MIN)
    } else if rotated & 1 == 0 {
        magnitude
    } else {
        -magnitude
    };
    usize::try_from(next.wrapping_sub(delta as u32)).map_err(|_| AirError::Limit)
}

fn fast_math_flags(flags: u64) -> Result<()> {
    if flags & !0xff != 0 {
        return Err(AirError::Unsupported);
    }
    // These flags permit optimizations; the emitted arithmetic keeps its stricter semantics.
    Ok(())
}

impl Graph {
    pub(super) fn triangles(&self) -> Result<BTreeMap<usize, Triangle>> {
        let mut triangles = BTreeMap::new();
        if !self
            .blocks
            .iter()
            .flat_map(|block| &block.steps)
            .any(|step| matches!(step.op, Op::Barrier { .. }))
        {
            return Ok(triangles);
        }
        let mut predecessors = vec![BTreeSet::new(); self.blocks.len()];
        for (from, block) in self.blocks.iter().enumerate() {
            let targets = match block.exit {
                Some(Exit::Jump(to)) => vec![to],
                Some(Exit::Branch { yes, no, .. }) => vec![yes, no],
                _ => vec![],
            };
            for to in targets {
                predecessors.get_mut(to).ok_or(AirError::Invalid)?.insert(from);
            }
        }
        let mut claimed = BTreeSet::new();
        for entry in 0..self.blocks.len() {
            if let Some(triangle) = Triangle::recognize(self, entry, &predecessors) {
                if !claimed.insert(triangle.arm()) {
                    return Err(AirError::Invalid);
                }
                triangles.insert(entry, triangle);
            }
        }
        Ok(triangles)
    }

    pub(super) fn read(types: &[Type], body: &Block, first: usize) -> Result<Self> {
        let (decl, records) = body.records.split_first().ok_or(AirError::Invalid)?;
        let &[count] = decl.fields.as_slice() else {
            return Err(AirError::Invalid);
        };
        let count = number(count)?;
        if decl.code != 1 || count == 0 {
            return Err(AirError::Invalid);
        }
        if count > 256 || records.len() > 65536 {
            return Err(AirError::Limit);
        }
        let mut blocks = (0..count).map(|_| BasicBlock::default()).collect::<Vec<_>>();
        let mut next = u32::try_from(first).map_err(|_| AirError::Limit)?;
        let mut here = 0;
        let mut forward = Vec::new();
        for r in records {
            let block = blocks.get_mut(here).ok_or(AirError::Invalid)?;
            let mut f = Operands {
                values: r.fields.iter(),
                next,
            };
            let dst = next as usize;
            let op = match r.code {
                2 => {
                    let a = f.typed(&mut forward)?;
                    let b = f.value()?;
                    let code = f.field()?;
                    f.flags()?;
                    Op::Binary(code, a, b)
                }
                3 => {
                    let source = f.typed(&mut forward)?;
                    let ty = f.field()?;
                    let op = f.field()?;
                    f.finish()?;
                    Op::Cast(op, source, ty)
                }
                6 => {
                    let vector = f.typed(&mut forward)?;
                    let lane = f.typed(&mut forward)?;
                    f.finish()?;
                    Op::Extract(vector, lane)
                }
                9 | 28 => {
                    let a = f.typed(&mut forward)?;
                    let b = f.value()?;
                    let predicate = f.field()?;
                    f.flags()?;
                    Op::Compare(predicate, a, b)
                }
                10 | 11 => {
                    block.exit = Some(match (r.code, r.fields.as_slice()) {
                        (10, []) => Exit::Return,
                        (11, &[to]) => Exit::Jump(label(to, count)?),
                        (11, &[yes, no, _]) => {
                            f.field()?;
                            f.field()?;
                            Exit::Branch {
                                yes: label(yes, count)?,
                                no: label(no, count)?,
                                test: f.value()?,
                            }
                        }
                        _ => return Err(AirError::Unsupported),
                    });
                    here += 1;
                    continue;
                }
                16 => {
                    if !block.steps.is_empty() {
                        return Err(AirError::Invalid);
                    }
                    let ty = f.field()?;
                    if !f.values.len().is_multiple_of(2) {
                        if plain(types, ty)? != Kind::Float {
                            return Err(AirError::Invalid);
                        }
                        fast_math_flags(f.values.next_back().copied().ok_or(AirError::Invalid)?)?;
                    }
                    let mut incoming = BTreeMap::new();
                    while f.values.len() != 0 {
                        let value = phi_value(next, f.field()?)?;
                        let from = label(f.field()?, count)?;
                        if incoming.insert(from, value).is_some() {
                            return Err(AirError::Invalid);
                        }
                    }
                    if incoming.is_empty() {
                        return Err(AirError::Invalid);
                    }
                    block.phis.push(Phi { dst, ty, incoming });
                    next = next.checked_add(1).ok_or(AirError::Limit)?;
                    continue;
                }
                20 => {
                    let p = f.typed(&mut forward)?;
                    let ty = f.field()?;
                    f.memory_order()?;
                    Op::Load(ty, p)
                }
                29 => {
                    let yes = f.typed(&mut forward)?;
                    let no = f.value()?;
                    let test = f.typed(&mut forward)?;
                    f.flags()?;
                    Op::Select(test, yes, no)
                }
                34 => {
                    let _attributes = f.field()?;
                    const EXPLICIT_FUNCTION_TYPE: u64 = 1 << 15;
                    const TAIL_CALL: u64 = 1;
                    const FAST_MATH: u64 = 1 << 17;
                    let markers = f.field()?;
                    if markers & EXPLICIT_FUNCTION_TYPE == 0
                        || markers & !(TAIL_CALL | EXPLICIT_FUNCTION_TYPE | FAST_MATH) != 0
                    {
                        return Err(AirError::Unsupported);
                    }
                    let fast_math = if markers & FAST_MATH != 0 {
                        let flags = f.field()?;
                        if flags == 0 {
                            return Err(AirError::Invalid);
                        }
                        fast_math_flags(flags)?;
                        Some(flags)
                    } else {
                        None
                    };
                    let signature = f.field()?;
                    let Type::Function { result, params } = ty(types, signature)? else {
                        return Err(AirError::Invalid);
                    };
                    if fast_math.is_some() && !matches!(ty(types, *result)?, Type::Float) {
                        return Err(AirError::Invalid);
                    }
                    let callee = f.typed(&mut forward)?;
                    if params.len() > 3 || f.values.len() != params.len() {
                        return Err(AirError::Unsupported);
                    }
                    if matches!(ty(types, *result)?, Type::Void) {
                        if params.len() != 3 {
                            return Err(AirError::Unsupported);
                        }
                        Op::Barrier {
                            signature,
                            callee,
                            arguments: [f.value()?, f.value()?, f.value()?],
                        }
                    } else if matches!(ty(types, *result)?, Type::Float | Type::Int(32)) {
                        let arguments = (0..params.len()).map(|_| f.value()).collect::<Result<Vec<_>>>()?;
                        Op::Call {
                            signature,
                            callee,
                            arguments,
                        }
                    } else {
                        return Err(AirError::Unsupported);
                    }
                }
                43 => {
                    if f.field()? > 1 {
                        return Err(AirError::Unsupported);
                    }
                    let ty = f.field()?;
                    let p = f.typed(&mut forward)?;
                    if !(1..=16).contains(&f.values.len()) {
                        return Err(AirError::Unsupported);
                    }
                    let mut indices = Vec::new();
                    while f.values.len() != 0 {
                        indices.push(f.typed(&mut forward)?);
                    }
                    Op::Gep(ty, p, indices)
                }
                44 => {
                    let p = f.typed(&mut forward)?;
                    let value = f.typed(&mut forward)?;
                    f.memory_order()?;
                    Op::Store(p, value)
                }
                _ => return Err(AirError::Unsupported),
            };
            let defines = !matches!(op, Op::Store(_, _) | Op::Barrier { .. });
            block.steps.push(Step {
                dst: defines.then_some(dst),
                op,
            });
            if defines {
                next = next.checked_add(1).ok_or(AirError::Limit)?;
            }
        }
        if here != count {
            return Err(AirError::Invalid);
        }
        Ok(Self {
            blocks,
            total_values: next as usize,
            forward_types: forward,
        })
    }

    pub(super) fn verify_barrier_control(
        &self,
        state: &State<'_>,
        triangles: &BTreeMap<usize, Triangle>,
    ) -> Result<()> {
        let initial = &state.initial;
        if !self
            .blocks
            .iter()
            .flat_map(|b| &b.steps)
            .any(|s| matches!(s.op, Op::Barrier { .. }))
        {
            return Ok(());
        }
        // The WGSL dispatcher branches on block_id. Every branch that can update it must
        // agree across the workgroup, including loop backedges that carry PHI values.
        let mut dependencies = vec![Vec::new(); self.total_values];
        let mut varying = vec![false; self.total_values];
        for (id, value) in initial.iter().enumerate() {
            varying[id] =
                matches!(value, Value::Coordinate(coordinate, _) if *coordinate != super::super::ir::Coordinate::Group);
        }
        let mut pending = Vec::new();
        for (entry, block) in self.blocks.iter().enumerate() {
            if let Some(Exit::Branch { test, .. }) = block.exit
                && !triangles.contains_key(&entry)
            {
                pending.push(test);
            }
            for phi in &block.phis {
                dependencies[phi.dst].extend(phi.incoming.values().copied());
            }
            for step in &block.steps {
                let Some(id) = step.dst else { continue };
                let inputs = &mut dependencies[id];
                match &step.op {
                    Op::Load(_, pointer) => {
                        let uniform_constant = match state.kind(*pointer)? {
                            Kind::Pointer(region @ Region::Storage(_)) => {
                                let buffer = state.buffer(region)?;
                                buffer.read_only && buffer.address_space == Some(BufferAddressSpace::Constant)
                            }
                            _ => false,
                        };
                        if uniform_constant {
                            inputs.push(*pointer);
                        } else {
                            varying[id] = true;
                        }
                    }
                    Op::Binary(_, a, b) | Op::Compare(_, a, b) | Op::Extract(a, b) => inputs.extend([*a, *b]),
                    Op::Cast(_, a, _) => inputs.push(*a),
                    Op::Select(test, a, b) => inputs.extend([*test, *a, *b]),
                    Op::Gep(_, p, indices) => {
                        inputs.push(*p);
                        inputs.extend(indices);
                    }
                    Op::Call { arguments, .. } => inputs.extend(arguments),
                    Op::Barrier { .. } | Op::Store(..) => return Err(AirError::Invalid),
                }
            }
        }
        for (&entry, triangle) in triangles {
            let Some(Exit::Branch { test, .. }) = self.blocks[entry].exit else {
                return Err(AirError::Invalid);
            };
            for phi in &self.blocks[triangle.join()].phis {
                dependencies[phi.dst].push(test);
            }
        }
        let mut visited = vec![false; self.total_values];
        while let Some(id) = pending.pop() {
            if varying[id] {
                return Err(AirError::Unsupported);
            }
            if !std::mem::replace(&mut visited[id], true) {
                pending.extend(&dependencies[id]);
            }
        }
        Ok(())
    }

    pub(super) fn verify_edges(&self, first: usize) -> Result<()> {
        let count = self.blocks.len();
        let mut predecessors = vec![BTreeSet::new(); count];
        for (from, block) in self.blocks.iter().enumerate() {
            match block.exit.as_ref().ok_or(AirError::Invalid)? {
                Exit::Return => {}
                Exit::Jump(to) => {
                    predecessors[*to].insert(from);
                }
                Exit::Branch { yes, no, .. } => {
                    predecessors[*yes].insert(from);
                    predecessors[*no].insert(from);
                }
            }
        }
        if !predecessors[0].is_empty() {
            return Err(AirError::Invalid);
        }
        let mut dom = vec![[u64::MAX; 4]; count];
        dom[0] = [1, 0, 0, 0];
        loop {
            let mut changed = false;
            for b in 1..count {
                let mut bits = if predecessors[b].is_empty() {
                    [0; 4]
                } else {
                    [u64::MAX; 4]
                };
                for &p in &predecessors[b] {
                    for (set, parent) in bits.iter_mut().zip(dom[p]) {
                        *set &= parent;
                    }
                }
                bits[b / 64] |= 1 << (b % 64);
                if dom[b] != bits {
                    dom[b] = bits;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut defs = vec![None; self.total_values];
        for (b, block) in self.blocks.iter().enumerate() {
            for phi in &block.phis {
                defs[phi.dst] = Some((b, 0));
            }
            for (pos, step) in block.steps.iter().enumerate() {
                if let Some(dst) = step.dst {
                    defs[dst] = Some((b, pos + 1));
                }
            }
        }
        let check = |id: Id, b: usize, pos: usize| -> Result<()> {
            if id < first {
                return Ok(());
            }
            let (owner, at) = defs.get(id).copied().flatten().ok_or(AirError::Invalid)?;
            if dom[b][owner / 64] & (1 << (owner % 64)) == 0 || (owner == b && at >= pos) {
                return Err(AirError::Invalid);
            }
            Ok(())
        };
        for (b, block) in self.blocks.iter().enumerate() {
            for phi in &block.phis {
                if !phi.incoming.keys().eq(predecessors[b].iter()) {
                    return Err(AirError::Invalid);
                }
                for (&from, &value) in &phi.incoming {
                    check(value, from, usize::MAX)?;
                }
            }
            for (pos, step) in block.steps.iter().enumerate() {
                let position = pos + 1;
                match step.op {
                    Op::Binary(_, a, c) | Op::Compare(_, a, c) | Op::Extract(a, c) | Op::Store(a, c) => {
                        check(a, b, position)?;
                        check(c, b, position)?;
                    }
                    Op::Gep(_, ptr, ref indices) => {
                        check(ptr, b, position)?;
                        for &index in indices {
                            check(index, b, position)?;
                        }
                    }
                    Op::Barrier { callee, arguments, .. } => {
                        check(callee, b, position)?;
                        for arg in arguments {
                            check(arg, b, position)?;
                        }
                    }
                    Op::Call {
                        callee, ref arguments, ..
                    } => {
                        check(callee, b, position)?;
                        for &argument in arguments {
                            check(argument, b, position)?;
                        }
                    }
                    Op::Load(_, a) | Op::Cast(_, a, _) => check(a, b, position)?,
                    Op::Select(t, a, c) => {
                        check(t, b, position)?;
                        check(a, b, position)?;
                        check(c, b, position)?;
                    }
                }
            }
            if let Some(Exit::Branch { test, .. }) = block.exit {
                check(test, b, usize::MAX)?;
            }
        }
        Ok(())
    }
}
