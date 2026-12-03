use std::sync::Arc;

use axum::{
    Json,
    extract::{
        Path, State,
        rejection::{JsonRejection, PathRejection},
    },
};
use board_domain::board::{Board, Permission};
use board_runtime::{
    access::Caller,
    board_schemas::{BoardSchemaError, DataSchema, NewSchema},
};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Number, Value, json};

use super::{ReadError, Reads, authenticate_scoped, scope::Scope};

const INVALID_ID: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_schema_id",
    "a schema ID is name@version, such as sandbox@1",
);
const INVALID_REQUEST: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_request",
    "invalid schema registration request",
);
const UNAVAILABLE: ReadError = ReadError(
    StatusCode::SERVICE_UNAVAILABLE,
    "unavailable",
    "schema registry is unavailable",
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RegisterBody {
    name: String,
    version: Number,
    #[serde(default, deserialize_with = "description")]
    description: Option<String>,
    schema: Map<String, Value>,
}

fn description<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

async fn admit(reads: &Reads, caller: &Caller, scope: Option<&Scope>) -> Result<Board, ReadError> {
    let state = reads
        .gateway
        .store
        .board_state(&reads.board)
        .await
        .map_err(|_| UNAVAILABLE)?;
    if state.name().is_none() {
        return Err(ReadError(StatusCode::NOT_FOUND, "board_not_found", "board not found"));
    }
    let native = state.access_summary(&caller.access);
    let admitted = match scope {
        Some(scope) => scope
            .summary(native)?
            .values()
            .any(|permissions| permissions.contains(&Permission::Read)),
        None => native.values().any(|permissions| !permissions.is_empty()),
    };
    if !admitted {
        return Err(ReadError(StatusCode::FORBIDDEN, "forbidden", "board access required"));
    }
    Ok(state)
}

fn view(schema: DataSchema) -> Value {
    json!({
        "id": schema.id(),
        "name": schema.definition.name,
        "version": schema.definition.version,
        "description": schema.definition.description,
        "schema": schema.definition.schema,
        "builtIn": schema.built_in(),
        "by": schema.registered_by,
        "at": schema.registered_at_rfc3339(),
    })
}

pub(super) async fn list(State(reads): State<Arc<Reads>>, headers: HeaderMap) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    admit(&reads, &caller, scope.as_ref()).await?;
    let schemas = reads
        .gateway
        .store
        .board_schemas
        .list(&reads.board)
        .await
        .map_err(schema_error)?
        .into_iter()
        .map(view)
        .collect::<Vec<_>>();
    Ok(Json(json!({ "schemas": schemas })))
}

pub(super) async fn detail(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    admit(&reads, &caller, scope.as_ref()).await?;
    let Path(id) = path.map_err(|_| INVALID_ID)?;
    let schema = reads
        .gateway
        .store
        .board_schemas
        .get(&reads.board, &id)
        .await
        .map_err(schema_error)?;
    Ok(Json(json!({ "schema": view(schema) })))
}

pub(super) async fn register(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Json<RegisterBody>, JsonRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    if scope.is_some() {
        return Err(ReadError(
            StatusCode::FORBIDDEN,
            "forbidden",
            "scoped credentials cannot register schemas",
        ));
    }
    let state = admit(&reads, &caller, None).await?;
    if !state
        .resolve_board(&caller.access)
        .permissions
        .contains(&Permission::Manage)
    {
        return Err(ReadError(
            StatusCode::FORBIDDEN,
            "forbidden",
            "registering a schema requires manage at *",
        ));
    }
    let Json(body) = body.map_err(|_| INVALID_REQUEST)?;
    let version = body
        .version
        .as_f64()
        .filter(|version| version.fract() == 0.0 && (1.0..=f64::from(u32::MAX)).contains(version))
        .ok_or(INVALID_REQUEST)? as u32;
    let schema = reads
        .gateway
        .store
        .board_schemas
        .register(
            &reads.board,
            &caller.actor(),
            NewSchema {
                name: body.name,
                version,
                description: body.description,
                schema: Value::Object(body.schema),
            },
        )
        .await
        .map_err(|error| match error.downcast_ref::<BoardSchemaError>() {
            Some(BoardSchemaError::InvalidId | BoardSchemaError::InvalidDescription) => INVALID_REQUEST,
            _ => schema_error(error),
        })?;
    Ok(Json(json!({
        "schema": view(schema.schema),
        "created": schema.created,
    })))
}

fn schema_error(error: anyhow::Error) -> ReadError {
    match error.downcast_ref::<BoardSchemaError>() {
        Some(BoardSchemaError::InvalidId) => INVALID_ID,
        Some(BoardSchemaError::NotFound) => ReadError(StatusCode::NOT_FOUND, "schema_not_found", "schema not found"),
        Some(BoardSchemaError::Reserved) => ReadError(
            StatusCode::CONFLICT,
            "reserved_schema",
            "the name belongs to a built-in schema",
        ),
        Some(BoardSchemaError::ImmutableDefinition) => ReadError(
            StatusCode::CONFLICT,
            "schema_immutable",
            "already registered with another definition. Register a new version.",
        ),
        Some(BoardSchemaError::ImmutableDescription) => ReadError(
            StatusCode::CONFLICT,
            "schema_immutable",
            "already registered with another description. Register a new version.",
        ),
        Some(BoardSchemaError::InvalidDefinition) => {
            ReadError(StatusCode::BAD_REQUEST, "invalid_schema", "invalid schema definition")
        }
        Some(BoardSchemaError::TooMany) => ReadError(
            StatusCode::BAD_REQUEST,
            "too_many_schemas",
            "a board registers at most 500 schema versions",
        ),
        _ => UNAVAILABLE,
    }
}
