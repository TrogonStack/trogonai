#![allow(clippy::expect_used)]

//! Registry lookup and MCP catalog resolution for a large tool list.
#![allow(missing_docs)]

use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use criterion::{Criterion, criterion_group, criterion_main};
use serde::Serialize;
use trogonai_harness_contracts::{PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_mcp::runtime::{DynamicToolCaller, RuntimeError};
use trogonai_harness_tooling::{Registry, resolve};
use trogonai_harness_types::ToolName;

const CATALOG: usize = 1_000;

fn tune<'a>(c: &'a mut Criterion, name: &str) -> criterion::BenchmarkGroup<'a, criterion::measurement::WallTime> {
    let mut group = c.benchmark_group(name);
    group.sample_size(10);
    group.warm_up_time(Duration::from_millis(200));
    group.measurement_time(Duration::from_millis(500));
    group
}

struct Named {
    spec: ToolSpec,
}

#[async_trait(?Send)]
impl Tool for Named {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text("ok"))
    }
}

#[derive(Serialize)]
struct EmptyObjectSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    properties: EmptyProperties,
}

#[derive(Serialize)]
struct EmptyProperties {}

fn empty_object_schema() -> serde_json::Value {
    serde_json::to_value(EmptyObjectSchema {
        kind: "object",
        properties: EmptyProperties {},
    })
    .expect("an object schema of fixed strings always serializes")
}

fn spec(index: usize) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(format!("mcp_tool_{index}")).expect("name"),
        description: "A catalog entry.".to_owned(),
        input_schema: empty_object_schema(),
        risk: ToolRisk::ReadOnly,
        permission_target: PermissionTarget::ToolName,
        permission_category: None,
    }
}

fn filled() -> (Registry, ToolName) {
    let mut registry = Registry::new();
    for index in 0..CATALOG {
        registry
            .register(Arc::new(Named { spec: spec(index) }))
            .expect("register");
    }
    let needle = ToolName::new(format!("mcp_tool_{}", CATALOG - 1)).expect("name");
    (registry, needle)
}

fn lookup(c: &mut Criterion) {
    let (registry, needle) = filled();
    let mut group = tune(c, "tooling_registry");
    group.bench_function("get_1000", |b| {
        b.iter(|| {
            black_box(
                registry
                    .get(black_box(&needle))
                    .expect("registered")
                    .spec()
                    .name
                    .as_str()
                    .len(),
            )
        });
    });
    group.finish();
}

struct Idle;

#[async_trait(?Send)]
impl DynamicToolCaller for Idle {
    async fn call(
        &self,
        _name: &str,
        _arguments_json: &str,
    ) -> Result<Option<trogonai_harness_mcp::call_result::CallResult>, RuntimeError> {
        Ok(None)
    }
}

fn catalog(c: &mut Criterion) {
    let names: Vec<String> = (0..CATALOG).map(|index| format!("mcp_tool_{index}")).collect();
    let advertised: Vec<&str> = names.iter().map(String::as_str).collect();
    let needle = names.last().expect("catalog");
    // A caller is required: without one, resolve returns before scanning the catalog.
    let caller: Arc<dyn DynamicToolCaller> = Arc::new(Idle);
    let mut group = tune(c, "tooling_mcp");
    group.bench_function("resolve_1000", |b| {
        b.iter(|| {
            black_box(resolve(
                black_box(&advertised),
                Some(black_box(&caller)),
                black_box(needle),
            ))
        });
    });
    group.finish();
}

criterion_group!(benches, lookup, catalog);
criterion_main!(benches);
