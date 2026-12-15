//! Stored minimized schedules and their replay format.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::model::{Bounds, Event, Mode, RunConfig, Workload};

pub const FIXTURE_DIR: &str = "tests/fixtures/simulation";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Case {
    pub name: String,
    pub seed: u64,
    pub workload: Workload,
    pub bounds: Bounds,
    pub mode: Mode,
    pub events: Vec<Event>,
    pub expected_invariant: Option<String>,
    pub note: String,
}

impl Case {
    pub fn new(
        name: impl Into<String>,
        config: &RunConfig,
        expected_invariant: Option<String>,
        note: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            seed: config.seed,
            workload: config.workload,
            bounds: config.bounds,
            mode: config.mode,
            events: config.events.clone(),
            expected_invariant,
            note: note.into(),
        }
    }

    pub fn config(&self) -> RunConfig {
        RunConfig {
            seed: self.seed,
            workload: self.workload,
            bounds: self.bounds,
            mode: self.mode,
            events: self.events.clone(),
        }
    }
}

pub fn fixture_path(name: &str) -> PathBuf {
    Path::new(FIXTURE_DIR).join(format!("{name}.json"))
}

pub fn write_case(case: &Case) -> std::io::Result<()> {
    let path = fixture_path(&case.name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(case).expect("case serializes");
    fs::write(path, body + "\n")
}

pub fn load_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    let Ok(entries) = fs::read_dir(FIXTURE_DIR) else {
        return cases;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    paths.sort();
    for path in paths {
        let body = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let case: Case = serde_json::from_str(&body)
            .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
        cases.push(case);
    }
    cases
}
