use super::*;
use crate::air::Record;

mod config;
mod control_tests;
mod intrinsics_tests;
mod validation_tests;

fn function(records: &[(u64, &[u64])]) -> Block {
    Block {
        id: 12,
        records: records
            .iter()
            .map(|(code, fields)| Record {
                code: *code,
                fields: fields.to_vec(),
                blob: Vec::new(),
            })
            .collect(),
        children: vec![],
    }
}
