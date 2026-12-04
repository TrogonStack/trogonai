use super::{Exit, Graph, Op, triangle_arm::TriangleArm};
use std::collections::BTreeSet;

pub(super) struct Triangle {
    arm: usize,
    join: usize,
    through: TriangleArm,
}

impl Triangle {
    pub(super) fn recognize(graph: &Graph, entry: usize, predecessors: &[BTreeSet<usize>]) -> Option<Self> {
        let Exit::Branch { yes, no, .. } = graph.blocks.get(entry)?.exit.as_ref()? else {
            return None;
        };
        for (arm, join, through) in [(*yes, *no, TriangleArm::Yes), (*no, *yes, TriangleArm::No)] {
            if arm == entry || join == entry || arm == join {
                continue;
            }
            let block = graph.blocks.get(arm)?;
            graph.blocks.get(join)?;
            if !matches!(block.exit, Some(Exit::Jump(target)) if target == join)
                || block.steps.iter().any(|step| matches!(step.op, Op::Barrier { .. }))
                || predecessors.get(arm)?.len() != 1
                || !predecessors[arm].contains(&entry)
            {
                continue;
            }
            return Some(Self { arm, join, through });
        }
        None
    }

    pub(super) fn arm(&self) -> usize {
        self.arm
    }

    pub(super) fn join(&self) -> usize {
        self.join
    }

    pub(super) fn through(&self) -> TriangleArm {
        self.through
    }
}
