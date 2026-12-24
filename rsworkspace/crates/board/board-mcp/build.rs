#[path = "../board-client/descriptor/mod.rs"]
mod descriptor;

use anyhow::{Context, Result};
use heck::ToSnakeCase;
use prost::Message;
use prost_types::{FileDescriptorProto, FileDescriptorSet};
use std::fs;

/// The leading comment of an RPC, on one line.
fn description(file: &FileDescriptorProto, service: usize, method: usize) -> Option<String> {
    // Field numbers of FileDescriptorProto.service and ServiceDescriptorProto.method.
    let path = [6, i32::try_from(service).ok()?, 2, i32::try_from(method).ok()?];
    let location = file
        .source_code_info
        .as_ref()?
        .location
        .iter()
        .find(|l| l.path == path)?;
    let text = location
        .leading_comments()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

fn main() -> Result<()> {
    let out = descriptor::output_directory()?;
    let descriptor = descriptor::board_descriptor()?;
    let set = FileDescriptorSet::decode(fs::read(descriptor)?.as_slice())?;
    let (file, service_index, service) = set
        .file
        .iter()
        .flat_map(|f| f.service.iter().enumerate().map(move |(i, s)| (f, i, s)))
        .find(|(_, _, s)| s.name() == "BoardService")
        .context("missing BoardService descriptor")?;
    let mut methods = Vec::new();
    let mut arms = Vec::new();
    for (method_index, method) in service.method.iter().enumerate() {
        // A delegated credential belongs to an SDK transport, never a tool result.
        if method.name() == "NarrowHandle" {
            continue;
        }
        let call = method.name().to_snake_case();
        let name = format!("board_{call}");
        let input = method
            .input_type()
            .rsplit_once('.')
            .context("missing input message name")?
            .1;
        let schema = method.input_type().trim_start_matches('.');
        // A tool is only as useful as its description: the proto comment on the RPC is the single source.
        let help = description(file, service_index, method_index)
            .with_context(|| format!("RPC {} needs a leading comment describing it", method.name()))?;
        methods.push(format!("({name:?},{schema:?},{help:?})"));
        let request = format!("serde_json::from_value::<api::{input}>(args)?");
        if method.server_streaming() {
            let event = method
                .output_type()
                .rsplit_once('.')
                .context("missing output message name")?
                .1;
            arms.push(format!("{name:?} => {{ let mut stream=self.client.{call}({request}).await?; let item=stream.message::<api::{event}>().await?.context(\"feed ended\")?; Ok(serde_json::to_value(item.to_owned_message())?) }}"));
        } else {
            arms.push(format!(
                "{name:?} => Ok(serde_json::to_value(self.client.{call}({request}).await?.into_owned())?)"
            ));
        }
    }
    fs::write(
        out.join("constants.rs"),
        format!("pub(super) const METHODS:&[(&str,&str,&str)]=&[{}];", methods.join(",")),
    )?;
    fs::write(
        out.join("methods.rs"),
        format!(
            "impl BoardTools {{ async fn invoke(&self, name:&str,args:Value)->Result<Value> {{ match name {{ {}, _=>anyhow::bail!(\"unknown Board tool\") }} }} }}",
            arms.join(",")
        ),
    )?;
    Ok(())
}
