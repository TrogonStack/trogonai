#[path = "../board-client/descriptor/mod.rs"]
mod descriptor;

use anyhow::{Context, ensure};
use buffa::Message;
use buffa_descriptor::generated::descriptor::{FileDescriptorProto, FileDescriptorSet};
use heck::ToSnakeCase;
use serde_json::Value;
use std::{
    fs,
    io::{self, Write},
};

fn main() -> anyhow::Result<()> {
    let openapi = "../board-client/openapi.yaml";
    writeln!(io::stdout().lock(), "cargo:rerun-if-changed={openapi}")?;
    let out = descriptor::output_directory()?;
    let descriptor = descriptor::board_descriptor()?;
    let set = FileDescriptorSet::decode_from_slice(&fs::read(descriptor)?)?;
    let spec: Value = serde_yaml_ng::from_str(&fs::read_to_string(openapi)?)?;
    let paths = spec["paths"].as_object().context("OpenAPI paths must be an object")?;
    let mut operations = Vec::new();
    for (path, methods) in paths {
        let methods = methods
            .as_object()
            .with_context(|| format!("OpenAPI methods for {path} must be an object"))?;
        operations.extend(methods.iter().map(|(verb, operation)| (path, verb, operation)));
    }
    let mut routes = Vec::new();
    let mut arms = Vec::new();
    let mut handlers = Vec::new();
    let file = set
        .file
        .iter()
        .find(|file| file.name.as_deref() == Some(descriptor::CONTRACT))
        .context("Board contract missing from descriptor set")?;
    let service = file
        .service
        .iter()
        .find(|s| s.name.as_deref() == Some("BoardService"))
        .context("BoardService descriptor was not generated")?;
    // Keep custom options intact, without embedding all imported descriptors.
    let micro = FileDescriptorProto {
        package: file.package.clone(),
        service: vec![service.clone()],
        ..Default::default()
    };
    fs::write(out.join("board-service.binpb"), micro.encode_to_vec())?;
    for method in &service.method {
        let name = method.name.as_deref().context("missing Board method name")?;
        let input = method
            .input_type
            .as_deref()
            .context("missing Board request type")?
            .rsplit('.')
            .next()
            .context("invalid Board request type")?;
        let call = name.to_snake_case();
        let response = method
            .output_type
            .as_deref()
            .context("missing Board response type")?
            .rsplit('.')
            .next()
            .context("invalid Board response type")?;
        let response = if method.server_streaming.unwrap_or_default() {
            format!("ServiceStream<api::{response}>")
        } else {
            format!("api::{response}")
        };
        let board_field = set
            .file
            .iter()
            .filter(|file| file.package.as_deref() == Some("trogonai.board.v1alpha1"))
            .flat_map(|file| &file.message_type)
            .find(|message| message.name.as_deref() == Some(input))
            .context("Board request descriptor missing")?
            .field
            .iter()
            .find(|field| field.name.as_deref() == Some("board_id"));
        let receiver = match board_field {
            Some(field) if field.proto3_optional.unwrap_or_default() => {
                "self.for_board(input.board_id.unwrap_or_default()).await?"
            }
            Some(_) => "self.for_board(input.board_id).await?",
            None => "self",
        };
        handlers.push(format!(r#"
            async fn {call}(&self, ctx: RequestContext, input: ServiceRequest<'_, api::{input}>) -> ServiceResult<{response}> {{
                crate::telemetry::rpc("{name}", Box::pin({receiver}.handle_{call}(ctx, input))).await
            }}"#));
        let routes_for_method: Vec<_> = operations
            .iter()
            .copied()
            .filter(|(_, _, op)| {
                op["operationId"]
                    .as_str()
                    .and_then(|id| id.strip_prefix(&format!("trogonai.board.v1alpha1.BoardService.{name}")))
                    .is_some_and(|suffix| suffix.is_empty() || suffix.parse::<u32>().is_ok())
            })
            .collect();
        ensure!(!routes_for_method.is_empty(), "regenerate openapi.yaml for {name}");
        for (path, verb, op) in routes_for_method {
            let query: Vec<_> = op["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| p["in"] == "query")
                .map(|p| {
                    let name = p["name"].as_str().context("OpenAPI query parameter has no name")?;
                    let schema = &p["schema"];
                    let kind = match schema["type"].as_str() {
                        Some("boolean") => "Boolean",
                        Some("array") if schema["items"]["type"] == "string" => "RepeatedString",
                        _ => "String",
                    };
                    Ok(format!("({name:?}, QueryKind::{kind})"))
                })
                .collect::<anyhow::Result<_>>()?;
            let query = query.join(", ");
            // The custom verb is literal path text. Register it before a
            // resource route whose final parameter would also consume it.
            let specificity = path
                .split_inclusive('}')
                .map(|segment| {
                    segment
                        .split_once('{')
                        .map_or(segment.len(), |(literal, _)| literal.len())
                })
                .sum::<usize>();
            routes.push((
                std::cmp::Reverse(specificity),
                format!(
                    "Route {{ path:{path:?}, verb:{:?}, method:{name:?}, query:&[{query}] }}",
                    verb.to_uppercase()
                ),
            ));
        }
        let encode = if method.server_streaming.unwrap_or_default() {
            "stream_result(response.body, format)"
        } else {
            "unary_result(response.body, format)"
        };
        arms.push(format!(
            r#"
            {name:?} => |gateway, ctx, input, format| Box::pin(async move {{
                let wire = input.encode::<api::{input}>()?;
                let view = api::{input}::decode_view(&wire).map_err(|_| invalid())?;
                let response = Box::pin(gateway.{call}(ctx, ServiceRequest::from_parts(&view, &wire))).await?;
                {encode}
            }})
        "#
        ));
    }
    fs::write(
        out.join("observed_service.rs"),
        format!(
            "#[allow(refining_impl_trait, clippy::needless_lifetimes)] impl api::BoardService for Gateway {{ {} }}",
            handlers.join("\n")
        ),
    )?;
    routes.sort_by_key(|(specificity, _)| *specificity);
    let routes: Vec<_> = routes.into_iter().map(|(_, route)| route).collect();
    fs::write(
        out.join("routes.rs"),
        format!(
            r#"
            static ROUTES: &[Route] = &[{}];
            async fn dispatch(gateway: &Gateway, method: &str, ctx: RequestContext, input: Input, format: Format) -> Result<Output, ConnectError> {{
                let handler: RouteHandler = match method {{
                    {},
                    _ => return Err(ConnectError::new(ErrorCode::NotFound, "unknown Board operation")),
                }};
                handler(gateway, ctx, input, format).await
            }}"#,
            routes.join(","),
            arms.join(",")
        ),
    )?;
    Ok(())
}
