//! What a Vision call is allowed to answer with.

use std::fmt::Write as _;

use serde::Serialize;
use serde_json::Value;
use trogonai_harness_images::{ImageIdError, validate_image_ids};

use super::request::{ImageIdNotPositive, parse_image_id};

pub use crate::vision::constants::{
    MAX_PROVIDER_IMAGES_PER_BATCH, NATIVE_ROUTE_UNAVAILABLE_MESSAGE, PROVIDER_RESPONSE_FORMAT_DESCRIPTION,
    PROVIDER_RESPONSE_FORMAT_NAME,
};
use crate::vision::constants::{TRIMMED, WRITE_CANNOT_FAIL};

/// How much a result exceeded the budget it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputLimit {
    /// Bytes the result actually came to.
    pub observed_bytes: usize,
    /// Bytes the turn was willing to spend.
    pub configured_bytes: usize,
}

/// Why one image has no evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionFailure {
    /// The image could not be loaded or verified locally.
    ImageUnavailable,
    /// The provider answered, and the answer was not a Vision result.
    ProviderResponseInvalid,
    /// The evidence came to more than the turn's budget.
    OutputLimitExceeded(OutputLimit),
    /// No usable provider response was obtained.
    VisionUnavailable,
    /// The provider answered about other images but not this one.
    MissingProviderRecord,
}

/// [`VisionFailure`] without the detail, which is what the wire carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureCode {
    /// See [`VisionFailure::ImageUnavailable`].
    ImageUnavailable,
    /// See [`VisionFailure::ProviderResponseInvalid`].
    ProviderResponseInvalid,
    /// See [`VisionFailure::OutputLimitExceeded`].
    OutputLimitExceeded,
    /// See [`VisionFailure::VisionUnavailable`].
    VisionUnavailable,
    /// See [`VisionFailure::MissingProviderRecord`].
    MissingProviderRecord,
}

impl FailureCode {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ImageUnavailable => "image_unavailable",
            Self::ProviderResponseInvalid => "provider_response_invalid",
            Self::OutputLimitExceeded => "output_limit_exceeded",
            Self::VisionUnavailable => "vision_unavailable",
            Self::MissingProviderRecord => "missing_provider_record",
        }
    }
}

impl VisionFailure {
    /// The code this failure reports.
    #[must_use]
    pub const fn code(self) -> FailureCode {
        match self {
            Self::ImageUnavailable => FailureCode::ImageUnavailable,
            Self::ProviderResponseInvalid => FailureCode::ProviderResponseInvalid,
            Self::OutputLimitExceeded(_) => FailureCode::OutputLimitExceeded,
            Self::VisionUnavailable => FailureCode::VisionUnavailable,
            Self::MissingProviderRecord => FailureCode::MissingProviderRecord,
        }
    }

    /// Whether calling Vision again could plausibly answer differently.
    ///
    /// A local image that would not load is the one failure that is not worth
    /// repeating: nothing about the snapshot will have changed.
    #[must_use]
    pub const fn retryable(self) -> bool {
        !matches!(self, Self::ImageUnavailable)
    }

    /// What the model is told to do about it.
    #[must_use]
    pub const fn suggestion(self) -> &'static str {
        match self {
            Self::ImageUnavailable => "Explain the local image failure; do not retry the same snapshot unchanged.",
            Self::ProviderResponseInvalid => {
                "Try a later explicit Vision call if useful, or continue without visual claims."
            }
            Self::OutputLimitExceeded(_) => "Call Vision again with a narrower focus or fewer images.",
            Self::VisionUnavailable => "Retry later, change model or strategy, or continue without visual claims.",
            Self::MissingProviderRecord => "Call Vision again for only this image if its evidence is still needed.",
        }
    }

    fn message(self) -> String {
        match self {
            Self::ImageUnavailable => "Vision could not safely load or verify this image.".to_owned(),
            Self::ProviderResponseInvalid => "Vision received an invalid provider response after one retry.".to_owned(),
            Self::OutputLimitExceeded(limit) => format!(
                "Vision produced {} bytes; the configured budget is {} bytes.",
                limit.observed_bytes, limit.configured_bytes
            ),
            Self::VisionUnavailable => "Vision could not obtain a usable provider response.".to_owned(),
            Self::MissingProviderRecord => "Vision returned no record for this image.".to_owned(),
        }
    }
}

/// What Vision saw in one image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageEvidence {
    /// One-line account of the image.
    pub summary: String,
    /// Text legible in the image, verbatim.
    pub visible_text: Vec<String>,
    /// Anything else worth reporting.
    pub details: Vec<String>,
}

/// Whether one image produced evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageOutcome {
    /// Evidence was produced.
    Ok(ImageEvidence),
    /// It was not.
    Failed(VisionFailure),
}

/// What Vision reported about one image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisionImageResult {
    /// Catalog id the record is about.
    pub image_id: usize,
    /// What came of it.
    pub outcome: ImageOutcome,
}

/// What Vision reported about a batch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VisionResult {
    /// One record per requested image, in the order requested.
    pub images: Vec<VisionImageResult>,
}

/// Why a provider response is not a Vision result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VisionResultError {
    /// The response is not JSON.
    #[error("the vision response is not json")]
    InvalidVisionJson,
    /// The response is JSON but not a Vision result.
    #[error("the vision response is not a vision result")]
    InvalidVisionResult,
    /// A record named something that is not a catalog id.
    #[error("a record names something that is not a catalog id")]
    InvalidImageId,
    /// The call asked about no images at all.
    #[error("no image ids were requested")]
    EmptyImageIds,
    /// Two records named the same image.
    #[error("two records name the same image")]
    DuplicateImageId,
    /// A record named an image the call did not ask about.
    #[error("a record names an image this call did not ask about")]
    UnauthorizedImageId,
    /// The response was longer than the turn was willing to read.
    #[error("the vision response is longer than the configured budget")]
    ProviderResultTooLarge,
    /// The response covered more images than a batch may hold.
    #[error("the vision response covers more than {MAX_PROVIDER_IMAGES_PER_BATCH} images")]
    TooManyProviderImages,
}

impl VisionResultError {
    /// The name a trace records this by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::InvalidVisionJson => "InvalidVisionJson",
            Self::InvalidVisionResult => "InvalidVisionResult",
            Self::InvalidImageId => "InvalidImageId",
            Self::EmptyImageIds => "EmptyImageIds",
            Self::DuplicateImageId => "DuplicateImageId",
            Self::UnauthorizedImageId => "UnauthorizedImageId",
            Self::ProviderResultTooLarge => "ProviderResultTooLarge",
            Self::TooManyProviderImages => "TooManyProviderImages",
        }
    }
}

impl From<ImageIdNotPositive> for VisionResultError {
    fn from(ImageIdNotPositive: ImageIdNotPositive) -> Self {
        Self::InvalidImageId
    }
}

impl From<ImageIdError> for VisionResultError {
    fn from(error: ImageIdError) -> Self {
        match error {
            ImageIdError::Empty => Self::EmptyImageIds,
            ImageIdError::Invalid => Self::InvalidImageId,
            ImageIdError::Duplicate => Self::DuplicateImageId,
        }
    }
}

/// A batch size the provider schema cannot describe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a vision batch covers between 1 and {MAX_PROVIDER_IMAGES_PER_BATCH} images")]
pub struct VisionSchemaError;

/// Builds the response shape the provider is held to for one batch.
///
/// The shape pins the array length to the batch size in both directions, so a
/// provider that answers about the wrong number of images is refused by the
/// provider's own validator rather than here.
///
/// # Errors
///
/// Returns [`VisionSchemaError`] for a batch of zero or more than
/// [`MAX_PROVIDER_IMAGES_PER_BATCH`] images.
pub fn build_provider_response_schema(image_count: usize) -> Result<Value, VisionSchemaError> {
    if image_count == 0 || image_count > MAX_PROVIDER_IMAGES_PER_BATCH {
        return Err(VisionSchemaError);
    }
    let schema = ResponseSchema {
        kind: "object",
        properties: ResponseProperties {
            images: ImagesSchema {
                kind: "array",
                min_items: image_count,
                max_items: image_count,
                items: ImageItemSchema {
                    any_of: [
                        ImageShape::Evidence(EvidenceShape {
                            kind: "object",
                            properties: EvidenceProperties {
                                image_id: TypeOnly { kind: "integer" },
                                status: EnumOf {
                                    kind: "string",
                                    values: ["ok"],
                                },
                                summary: TypeOnly { kind: "string" },
                                visible_text: StringList {
                                    kind: "array",
                                    items: TypeOnly { kind: "string" },
                                },
                                details: StringList {
                                    kind: "array",
                                    items: TypeOnly { kind: "string" },
                                },
                            },
                            required: ["image_id", "status", "summary", "visible_text", "details"],
                            additional_properties: false,
                        }),
                        ImageShape::Unavailable(UnavailableShape {
                            kind: "object",
                            properties: UnavailableProperties {
                                image_id: TypeOnly { kind: "integer" },
                                status: EnumOf {
                                    kind: "string",
                                    values: ["failed"],
                                },
                                error: EnumOf {
                                    kind: "string",
                                    values: ["vision_unavailable"],
                                },
                            },
                            required: ["image_id", "status", "error"],
                            additional_properties: false,
                        }),
                    ],
                },
            },
        },
        required: ["images"],
        additional_properties: false,
    };
    Ok(serde_json::to_value(schema).unwrap_or(Value::Null))
}

/// A JSON Schema property that fixes only its type.
#[derive(Serialize)]
struct TypeOnly {
    #[serde(rename = "type")]
    kind: &'static str,
}

/// A JSON Schema property restricted to a closed set of values.
#[derive(Serialize)]
struct EnumOf {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "enum")]
    values: [&'static str; 1],
}

/// A JSON Schema array of strings.
#[derive(Serialize)]
struct StringList {
    #[serde(rename = "type")]
    kind: &'static str,
    items: TypeOnly,
}

/// The properties of an image that produced evidence.
#[derive(Serialize)]
struct EvidenceProperties {
    image_id: TypeOnly,
    status: EnumOf,
    summary: TypeOnly,
    visible_text: StringList,
    details: StringList,
}

/// The shape of an image that produced evidence.
#[derive(Serialize)]
struct EvidenceShape {
    #[serde(rename = "type")]
    kind: &'static str,
    properties: EvidenceProperties,
    required: [&'static str; 5],
    #[serde(rename = "additionalProperties")]
    additional_properties: bool,
}

/// The properties of an image the provider could not read.
#[derive(Serialize)]
struct UnavailableProperties {
    image_id: TypeOnly,
    status: EnumOf,
    error: EnumOf,
}

/// The shape of an image the provider could not read.
#[derive(Serialize)]
struct UnavailableShape {
    #[serde(rename = "type")]
    kind: &'static str,
    properties: UnavailableProperties,
    required: [&'static str; 3],
    #[serde(rename = "additionalProperties")]
    additional_properties: bool,
}

/// One accepted shape for an image entry.
#[derive(Serialize)]
#[serde(untagged)]
enum ImageShape {
    Evidence(EvidenceShape),
    Unavailable(UnavailableShape),
}

/// The accepted shapes for an image entry.
#[derive(Serialize)]
struct ImageItemSchema {
    #[serde(rename = "anyOf")]
    any_of: [ImageShape; 2],
}

/// The schema of the image list.
#[derive(Serialize)]
struct ImagesSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "minItems")]
    min_items: usize,
    #[serde(rename = "maxItems")]
    max_items: usize,
    items: ImageItemSchema,
}

/// The properties of the response object.
#[derive(Serialize)]
struct ResponseProperties {
    images: ImagesSchema,
}

/// The response object schema.
#[derive(Serialize)]
struct ResponseSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    properties: ResponseProperties,
    required: [&'static str; 1],
    #[serde(rename = "additionalProperties")]
    additional_properties: bool,
}

/// Reads a provider's answer, up to the caller's capture bound.
///
/// A model that wrapped its answer in one ```` ```json ```` fence is read
/// through the fence. More than one fence is not: the answer would then be
/// ambiguous about which block is the result.
///
/// # Errors
///
/// Returns [`VisionResultError`] naming the first thing wrong with the answer.
pub fn parse_vision_provider_result(json: &str, max_result_bytes: usize) -> Result<VisionResult, VisionResultError> {
    if json.len() > max_result_bytes {
        return Err(VisionResultError::ProviderResultTooLarge);
    }
    let payload = single_json_fence_payload(json).unwrap_or(json);
    let root: Value = serde_json::from_str(payload).map_err(|_| VisionResultError::InvalidVisionJson)?;

    let object = exact_object(&root, &["images"]).ok_or(VisionResultError::InvalidVisionResult)?;
    let items = object
        .get("images")
        .and_then(Value::as_array)
        .ok_or(VisionResultError::InvalidVisionResult)?;
    if items.len() > MAX_PROVIDER_IMAGES_PER_BATCH {
        return Err(VisionResultError::TooManyProviderImages);
    }
    if items.is_empty() {
        return Err(VisionResultError::InvalidVisionResult);
    }

    let mut images: Vec<VisionImageResult> = Vec::with_capacity(items.len());
    for value in items {
        let record = parse_image_result(value)?;
        if images.iter().any(|previous| previous.image_id == record.image_id) {
            return Err(VisionResultError::DuplicateImageId);
        }
        images.push(record);
    }
    Ok(VisionResult { images })
}

fn single_json_fence_payload(bytes: &str) -> Option<&str> {
    const PREFIX: &str = "```json";
    const SUFFIX: &str = "```";

    let trimmed = bytes.trim_matches(TRIMMED);
    let after_prefix = trimmed.strip_prefix(PREFIX)?;
    if !after_prefix.starts_with('\n') && !after_prefix.starts_with('\r') {
        return None;
    }
    if !trimmed.ends_with(SUFFIX) {
        return None;
    }
    let body = &trimmed[PREFIX.len()..trimmed.len() - SUFFIX.len()];
    Some(body.trim_matches(TRIMMED))
}

/// Answers for every requested id, in the order requested.
///
/// An id the provider said nothing about is not dropped: it comes back as
/// [`VisionFailure::MissingProviderRecord`], so the model is told which image
/// went unanswered rather than being left to notice.
///
/// # Errors
///
/// Returns [`VisionResultError`] when the request is not a list of distinct
/// catalog ids, or when a provider record is malformed, repeated, or about an
/// image that was not requested.
pub fn merge_vision_results(
    requested_ids: &[usize],
    provider_records: &[VisionImageResult],
) -> Result<VisionResult, VisionResultError> {
    validate_image_ids(requested_ids)?;
    for (index, record) in provider_records.iter().enumerate() {
        validate_result_record(record)?;
        if provider_records[..index]
            .iter()
            .any(|previous| previous.image_id == record.image_id)
        {
            return Err(VisionResultError::DuplicateImageId);
        }
        if !requested_ids.contains(&record.image_id) {
            return Err(VisionResultError::UnauthorizedImageId);
        }
    }

    Ok(VisionResult {
        images: requested_ids
            .iter()
            .map(|&image_id| {
                provider_records
                    .iter()
                    .find(|record| record.image_id == image_id)
                    .cloned()
                    .unwrap_or(VisionImageResult {
                        image_id,
                        outcome: ImageOutcome::Failed(VisionFailure::MissingProviderRecord),
                    })
            })
            .collect(),
    })
}

/// Serializes a validated result for the model.
///
/// # Errors
///
/// Returns [`VisionResultError`] when the result would not survive being read
/// back: a zero id, a blank summary, or a byte budget that was not exceeded on
/// a record claiming it was.
pub fn stringify_vision_result(result: &VisionResult) -> Result<String, VisionResultError> {
    validate_vision_result(result)?;

    let mut out = String::from("{\"images\":[");
    for (index, image) in result.images.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write!(out, "{{\"image_id\":{},", image.image_id).expect(WRITE_CANNOT_FAIL);
        match &image.outcome {
            ImageOutcome::Ok(evidence) => {
                out.push_str("\"status\":\"ok\",\"summary\":");
                out.push_str(&encode(&evidence.summary));
                out.push_str(",\"visible_text\":");
                out.push_str(&encode(&evidence.visible_text));
                out.push_str(",\"details\":");
                out.push_str(&encode(&evidence.details));
            }
            ImageOutcome::Failed(failure) => {
                out.push_str("\"status\":\"failed\",\"error\":");
                write_failure_diagnostic(&mut out, *failure);
            }
        }
        out.push('}');
    }
    out.push_str("]}");
    Ok(out)
}

fn encode<T: Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn write_failure_diagnostic(out: &mut String, failure: VisionFailure) {
    out.push_str("{\"code\":");
    out.push_str(&encode(failure.code().as_str()));
    out.push_str(",\"message\":");
    out.push_str(&encode(&failure.message()));
    out.push_str(",\"retryable\":");
    out.push_str(if failure.retryable() { "true" } else { "false" });
    out.push_str(",\"suggestion\":");
    out.push_str(&encode(&failure.suggestion()));
    out.push('}');
}

fn exact_object<'value>(value: &'value Value, keys: &[&str]) -> Option<&'value serde_json::Map<String, Value>> {
    let object = value.as_object()?;
    if object.len() != keys.len() || !object.keys().all(|key| keys.contains(&key.as_str())) {
        return None;
    }
    Some(object)
}

fn parse_image_result(value: &Value) -> Result<VisionImageResult, VisionResultError> {
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .ok_or(VisionResultError::InvalidVisionResult)?;

    match status {
        "ok" => {
            let object = exact_object(value, &["image_id", "status", "summary", "visible_text", "details"])
                .ok_or(VisionResultError::InvalidVisionResult)?;
            Ok(VisionImageResult {
                image_id: parse_image_id(object.get("image_id").ok_or(VisionResultError::InvalidVisionResult)?)?,
                outcome: ImageOutcome::Ok(parse_evidence(object)?),
            })
        }
        "failed" => {
            let object =
                exact_object(value, &["image_id", "status", "error"]).ok_or(VisionResultError::InvalidVisionResult)?;
            let failure = object
                .get("error")
                .and_then(Value::as_str)
                .ok_or(VisionResultError::InvalidVisionResult)?;
            if failure != FailureCode::VisionUnavailable.as_str() {
                return Err(VisionResultError::InvalidVisionResult);
            }
            Ok(VisionImageResult {
                image_id: parse_image_id(object.get("image_id").ok_or(VisionResultError::InvalidVisionResult)?)?,
                outcome: ImageOutcome::Failed(VisionFailure::VisionUnavailable),
            })
        }
        _ => Err(VisionResultError::InvalidVisionResult),
    }
}

fn parse_evidence(object: &serde_json::Map<String, Value>) -> Result<ImageEvidence, VisionResultError> {
    Ok(ImageEvidence {
        summary: evidence_string(
            object.get("summary").ok_or(VisionResultError::InvalidVisionResult)?,
            true,
        )?,
        visible_text: evidence_list(
            object
                .get("visible_text")
                .ok_or(VisionResultError::InvalidVisionResult)?,
        )?,
        details: evidence_list(object.get("details").ok_or(VisionResultError::InvalidVisionResult)?)?,
    })
}

fn evidence_list(value: &Value) -> Result<Vec<String>, VisionResultError> {
    value
        .as_array()
        .ok_or(VisionResultError::InvalidVisionResult)?
        .iter()
        .map(|item| evidence_string(item, false))
        .collect()
}

fn evidence_string(value: &Value, require_nonempty: bool) -> Result<String, VisionResultError> {
    let text = value.as_str().ok_or(VisionResultError::InvalidVisionResult)?;
    if require_nonempty && text.trim_matches(TRIMMED).is_empty() {
        return Err(VisionResultError::InvalidVisionResult);
    }
    Ok(text.to_owned())
}

fn validate_vision_result(result: &VisionResult) -> Result<(), VisionResultError> {
    for (index, image) in result.images.iter().enumerate() {
        validate_result_record(image)?;
        if result.images[..index]
            .iter()
            .any(|previous| previous.image_id == image.image_id)
        {
            return Err(VisionResultError::DuplicateImageId);
        }
    }
    Ok(())
}

fn validate_result_record(record: &VisionImageResult) -> Result<(), VisionResultError> {
    if record.image_id == 0 {
        return Err(VisionResultError::InvalidImageId);
    }
    match &record.outcome {
        ImageOutcome::Ok(evidence) => {
            if evidence.summary.trim_matches(TRIMMED).is_empty() {
                return Err(VisionResultError::InvalidVisionResult);
            }
            Ok(())
        }
        ImageOutcome::Failed(VisionFailure::OutputLimitExceeded(limit))
            if limit.observed_bytes <= limit.configured_bytes =>
        {
            Err(VisionResultError::InvalidVisionResult)
        }
        ImageOutcome::Failed(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests;
