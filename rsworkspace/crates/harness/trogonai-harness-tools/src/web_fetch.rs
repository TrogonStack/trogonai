//! The `web_fetch` tool.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use trogonai_harness_contracts::{
    CallPresentation, LabelArgKind, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolSpec,
};
use trogonai_harness_session::web_fetch_artifacts::{Artifact, ArtifactError, StoreError};
use trogonai_harness_text::{DisplayUrl, is_model_safe};
use trogonai_harness_tooling::{
    ArtifactRef, ArtifactStoreUnreadable, CachedPage, InsertError, Kind, MAX_CONVERTED_CONTENT_BYTES,
};
use trogonai_harness_types::web::{ToolNetworkCall, ToolNetworkCallKind};
use trogonai_harness_types::{
    FetchedUrl, HttpStatus, ToolActivityKind, ToolCallId, ToolName, WebFetchCompletion, WebFetchProgress,
};

use crate::html_to_markdown::{self, Options};
use crate::http_fetch::{
    self, AddressResolver, FetchOptions, FetchOutcome, FetchSuccess, PinnedConnector, ResponseFailure,
    ResponseFailureKind, Transport,
};
use crate::url_policy::ValidatedUrl;
use crate::web_content::classify;
use crate::web_fetch_args::{WEB_FETCH_RISK, WebFetchInput};
use crate::web_fetch_output::{
    ArtifactReference, BINARY_BODY_PLACEHOLDER, FetchFailure, FetchView, artifact_state, failure_body, format_output,
    output_bytes,
};

/// Whoever is told how a fetch is going while it is still going.
///
/// A page that is slow to answer and a page that is slow to convert look the same from outside,
/// and the two things this reports are exactly that difference.
pub trait WebFetchProgressSink: Send + Sync {
    /// Says how the fetch made under `call` is going.
    fn report(&self, call: &ToolCallId, progress: WebFetchProgress);
}

/// What the runtime remembers about pages it fetched recently.
///
/// A trait rather than a held [`trogonai_harness_tooling::WebFetchCache`] because the cache
/// answers with `&mut self` and checks the artifact store on the way, and the store is reached
/// with `await` here: whoever owns both decides how they are locked, which is not something a
/// tool can decide on their behalf.
#[async_trait]
pub trait WebFetchMemory: Send + Sync {
    /// The page fetched from `submitted_url`, when one is still worth serving.
    ///
    /// # Errors
    ///
    /// [`ArtifactStoreUnreadable`] when the artifact an entry names could not be
    /// asked about, which is not the same answer as the entry being stale.
    async fn lookup(&self, submitted_url: &str) -> Result<Option<CachedPage>, ArtifactStoreUnreadable>;

    /// Keeps `page` for the next call that asks for the same url.
    ///
    /// # Errors
    ///
    /// [`InsertError`] when the page is larger than the runtime converts at all.
    async fn insert(&self, page: CachedPage) -> Result<(), InsertError>;
}

/// Where the bytes of a response nobody can read as text are put.
///
/// The write is `&self` where [`trogonai_harness_session::web_fetch_artifacts::Store`] takes
/// `&mut self`, for the same reason [`WebFetchMemory`] is a trait at all.
#[async_trait]
pub trait WebFetchArtifacts: Send + Sync {
    /// Which store this is, which is what a remembered page names.
    fn id(&self) -> &str;

    /// Writes `bytes` and answers with where they went.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the store would not take them.
    async fn write(&self, mime_type: &str, bytes: &[u8]) -> Result<Artifact, StoreError>;
}

/// Whether there is anywhere to put a fetched binary.
///
/// One value says the same thing and cannot be in that fourth state.
#[derive(Default)]
pub enum ArtifactStorage {
    /// Nothing keeps fetched bytes, and nothing was meant to.
    #[default]
    None,
    /// A store to write them into.
    Store(Arc<dyn WebFetchArtifacts>),
    /// A store was meant to be here, named by why it is not.
    Unavailable(String),
}

/// The pair a fetch dials through.
///
/// [`Transport`] borrows both halves, which suits one call and not a tool that
/// outlives every call it makes.
pub struct FetchTransport {
    resolver: Arc<dyn AddressResolver>,
    connector: Arc<dyn PinnedConnector>,
}

impl FetchTransport {
    /// A transport that looks up addresses with `resolver` and dials `connector`.
    #[must_use]
    pub fn new(resolver: Arc<dyn AddressResolver>, connector: Arc<dyn PinnedConnector>) -> Self {
        Self { resolver, connector }
    }

    fn borrowed(&self) -> Transport<'_> {
        Transport {
            resolver: self.resolver.as_ref(),
            connector: self.connector.as_ref(),
        }
    }
}

/// Reads one public page on the model's behalf.
pub struct WebFetchTool {
    spec: ToolSpec,
    transport: Option<FetchTransport>,
    memory: Option<Arc<dyn WebFetchMemory>>,
    artifacts: ArtifactStorage,
    progress: Option<Arc<dyn WebFetchProgressSink>>,
}

impl Default for WebFetchTool {
    fn default() -> Self {
        Self::new()
    }
}

impl WebFetchTool {
    /// The tool as a build with no way to reach the network offers it.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: tool_name(),
                description: trogonai_harness_tool_text::WEB_FETCH_DESCRIPTION.into(),
                // Shared with the HTTP component, so either serves the same tool.
                input_schema: crate::fs::shared_schema(trogonai_harness_tool_text::WEB_FETCH_SCHEMA),
                risk: WEB_FETCH_RISK,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            transport: None,
            memory: None,
            artifacts: ArtifactStorage::None,
            progress: None,
        }
    }

    /// The same tool, fetching through `transport`.
    #[must_use]
    pub fn fetching_through(mut self, transport: FetchTransport) -> Self {
        self.transport = Some(transport);
        self
    }

    /// The same tool, serving a page it fetched recently rather than fetching it.
    #[must_use]
    pub fn remembering_with(mut self, memory: Arc<dyn WebFetchMemory>) -> Self {
        self.memory = Some(memory);
        self
    }

    /// The same tool, keeping the bytes of what it cannot convert.
    #[must_use]
    pub fn storing_binaries(mut self, artifacts: ArtifactStorage) -> Self {
        self.artifacts = artifacts;
        self
    }

    /// The same tool, saying how each fetch is going as it goes.
    #[must_use]
    pub fn reporting_progress(mut self, sink: Arc<dyn WebFetchProgressSink>) -> Self {
        self.progress = Some(sink);
        self
    }

    async fn fetch_converted(
        &self,
        context: &ToolContext,
        url: &ValidatedUrl,
        transport: &FetchTransport,
        sent: &mut Vec<ToolNetworkCall>,
    ) -> Result<Converted, FetchFailure> {
        let clock = context.host.clock();
        self.say(
            &context.call_id,
            WebFetchProgress::Fetching(DisplayUrl::redacted(url.retrieval_url()).as_str().to_owned()),
        );

        let started_at = clock.now();
        let mark = clock.elapsed();
        let outcome = http_fetch::fetch(clock, url, &FetchOptions::default(), transport.borrowed()).await;
        let took = clock.elapsed().saturating_sub(mark);
        let attempt = ToolNetworkCall::new(ToolNetworkCallKind::WebFetch, started_at, took);

        match outcome {
            Err(error) => {
                sent.push(ToolNetworkCall {
                    failure: Some(error.name().to_owned()),
                    ..attempt
                });
                Err(FetchFailure::Transport(error.name().to_owned()))
            }
            Ok(FetchOutcome::Success(success)) => {
                sent.push(ToolNetworkCall {
                    status: Some(success.status.code()),
                    response_bytes: success.body.len() as u64,
                    ..attempt
                });
                self.say(
                    &context.call_id,
                    WebFetchProgress::Converting(DisplayUrl::redacted(&success.final_url).as_str().to_owned()),
                );
                Ok(convert(success))
            }
            Ok(FetchOutcome::Failure(failure)) => {
                sent.push(ToolNetworkCall {
                    status: Some(failure.status.code()),
                    response_bytes: failure.body.len() as u64,
                    ..attempt
                });
                Err(refusal(failure))
            }
            Ok(FetchOutcome::CrossHostRedirect(redirected_url)) => {
                sent.push(attempt);
                Err(FetchFailure::CrossHostRedirect { redirected_url })
            }
        }
    }

    async fn keep_bytes(
        &self,
        converted: &Converted,
        bytes: &[u8],
        submitted_url: &str,
    ) -> Result<Option<Artifact>, ToolError> {
        match &self.artifacts {
            ArtifactStorage::None => Ok(None),
            ArtifactStorage::Unavailable(reason) => {
                Err(refused(submitted_url, &FetchFailure::ArtifactStore(reason.clone())))
            }
            ArtifactStorage::Store(store) => {
                let artifact = store.write(&converted.mime_type, bytes).await.map_err(|error| {
                    refused(
                        submitted_url,
                        &FetchFailure::ArtifactStore(store_failure_name(&error).to_owned()),
                    )
                })?;
                self.remember(
                    converted.remembered(
                        submitted_url,
                        String::new(),
                        Some(ArtifactRef {
                            store_id: store.id().to_owned(),
                            handle: artifact.handle.as_str().to_owned(),
                            display_path: artifact.display_path.clone(),
                            byte_count: artifact.byte_count,
                        }),
                    ),
                    submitted_url,
                )
                .await?;
                Ok(Some(artifact))
            }
        }
    }

    async fn remember(&self, page: CachedPage, submitted_url: &str) -> Result<(), ToolError> {
        let Some(memory) = self.memory.as_ref() else {
            return Ok(());
        };
        memory.insert(page).await.map_err(|error| match error {
            InsertError::ContentTooLarge => refused(submitted_url, &FetchFailure::ConvertedContentTooLarge),
        })
    }

    fn say(&self, call: &ToolCallId, progress: WebFetchProgress) {
        if let Some(sink) = self.progress.as_ref() {
            sink.report(call, progress);
        }
    }

    fn completed(&self, view: &FetchView, took: Duration) -> ToolOutcome {
        ToolOutcome::text(format_output(view)).reporting_web_fetch(WebFetchCompletion {
            url: FetchedUrl::new(DisplayUrl::redacted(&view.final_url).as_str()),
            bytes: output_bytes(view),
            status: Some(view.status.code()),
            duration: took,
            cache_hit: view.cache_hit,
            artifact_state: artifact_state(view),
        })
    }
}

#[async_trait(?Send)]
impl Tool for WebFetchTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn is_available(&self, host: &trogonai_harness_host::Host) -> bool {
        let _ = host;
        self.transport.is_some()
    }

    fn guidance(&self) -> Option<&str> {
        Some(trogonai_harness_tool_text::WEB_FETCH_DESCRIPTION)
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Read)
            .labelled("Fetching", "Fetched")
            .naming(LabelArgKind::Url, "url")
    }

    fn call_reads_only(&self, arguments: &serde_json::Value) -> bool {
        WebFetchInput::decode(arguments).is_ok()
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = WebFetchInput::decode(&arguments)?;
        let url = input.url();
        let submitted_url = url.retrieval_url();
        let clock = context.host.clock();
        let mark = clock.elapsed();

        if let Some(memory) = self.memory.as_ref() {
            match memory.lookup(submitted_url).await {
                Ok(Some(page)) => {
                    let view = served(page);
                    return Ok(self.completed(&view, clock.elapsed().saturating_sub(mark)));
                }
                Ok(None) => {}
                Err(unreadable) => {
                    return Err(refused(submitted_url, &FetchFailure::ArtifactStore(unreadable.0)));
                }
            }
        }

        let Some(transport) = self.transport.as_ref() else {
            return Err(ToolError::Unsupported(self.unavailable_reason(&context.host)));
        };

        // Whatever happens after the request went out, the request is reported.
        let mut sent = Vec::new();
        match self.fetch_and_keep(context, url, transport, &mut sent).await {
            Ok(view) => Ok(self
                .completed(&view, clock.elapsed().saturating_sub(mark))
                .reporting_network_calls(sent)),
            Err(error) => Err(error.with_network_calls(sent)),
        }
    }
}

impl WebFetchTool {
    /// Fetches the page and keeps what came back, as the session will see it.
    async fn fetch_and_keep(
        &self,
        context: &ToolContext,
        url: &ValidatedUrl,
        transport: &FetchTransport,
        sent: &mut Vec<ToolNetworkCall>,
    ) -> Result<FetchView, ToolError> {
        let submitted_url = url.retrieval_url();
        let mut converted = self
            .fetch_converted(context, url, transport, sent)
            .await
            .map_err(|failure| refused(submitted_url, &failure))?;

        // A blocked connector may observe cancellation only after returning. Recheck
        // before persisting a result whose caller has already abandoned the request.
        if context.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        converted.artifact = match &converted.body {
            Body::Bytes(bytes) => self.keep_bytes(&converted, bytes, submitted_url).await?,
            Body::Readable(text) => {
                self.remember(converted.remembered(submitted_url, text.clone(), None), submitted_url)
                    .await?;
                None
            }
        };

        Ok(converted.view(false))
    }
}

/// What a fetched body turned into.
enum Body {
    /// Text the model is shown.
    Readable(String),
    /// Bytes that were kept rather than converted.
    Bytes(Vec<u8>),
}

/// A response, read.
struct Converted {
    final_url: String,
    status: HttpStatus,
    mime_type: String,
    content_kind: Kind,
    body: Body,
    artifact: Option<Artifact>,
}

impl Converted {
    fn remembered(
        &self,
        submitted_url: &str,
        converted_content: String,
        artifact_ref: Option<ArtifactRef>,
    ) -> CachedPage {
        CachedPage {
            submitted_url: submitted_url.to_owned(),
            final_url: self.final_url.clone(),
            status: self.status,
            mime_type: self.mime_type.clone(),
            content_kind: self.content_kind,
            converted_content,
            artifact_ref,
        }
    }

    fn view(self, cache_hit: bool) -> FetchView {
        let binary_byte_count = match &self.body {
            Body::Bytes(bytes) => bytes.len(),
            Body::Readable(_) => 0,
        };
        FetchView {
            final_url: self.final_url,
            status: self.status,
            mime_type: self.mime_type,
            content_kind: self.content_kind,
            converted_content: match self.body {
                Body::Readable(text) => text,
                Body::Bytes(_) => String::new(),
            },
            binary_byte_count,
            artifact: self.artifact.map(|artifact| ArtifactReference {
                handle: artifact.handle.as_str().to_owned(),
                display_path: artifact.display_path,
                byte_count: artifact.byte_count,
                retention_scope: artifact.retention_scope.as_str().to_owned(),
            }),
            cache_hit,
        }
    }
}

/// What a page fetched earlier is shown as.
fn served(page: CachedPage) -> FetchView {
    let binary_byte_count = page.artifact_ref.as_ref().map_or(0, |reference| reference.byte_count);
    FetchView {
        final_url: page.final_url,
        status: page.status,
        mime_type: page.mime_type,
        content_kind: page.content_kind,
        converted_content: page.converted_content,
        binary_byte_count,
        artifact: page.artifact_ref.map(|reference| {
            ArtifactReference::in_session(reference.handle, reference.display_path, reference.byte_count)
        }),
        cache_hit: true,
    }
}

/// How a body that arrived will be read.
///
/// A media type the server stated in bytes that are not text is a media type
/// nobody stated: it names nothing that can be matched against, and the bytes
/// themselves are the better witness.
fn convert(success: FetchSuccess) -> Converted {
    let content_type = success
        .content_type
        .as_deref()
        .and_then(|stated| std::str::from_utf8(stated).ok());
    let classification = classify(content_type, &success.body);
    let body = match classification.kind() {
        Kind::Binary => Body::Bytes(success.body),
        Kind::Html => Body::Readable(if is_model_safe(&success.body) {
            String::from_utf8_lossy(&html_to_markdown::convert(
                &success.body,
                Options::bounded(MAX_CONVERTED_CONTENT_BYTES),
            ))
            .into_owned()
        } else {
            BINARY_BODY_PLACEHOLDER.to_owned()
        }),
        Kind::Text => Body::Readable(if is_model_safe(&success.body) {
            String::from_utf8_lossy(&success.body).into_owned()
        } else {
            BINARY_BODY_PLACEHOLDER.to_owned()
        }),
    };
    Converted {
        final_url: success.final_url,
        status: success.status,
        mime_type: classification.mime_type().to_owned(),
        content_kind: classification.kind(),
        body,
        artifact: None,
    }
}

/// The same refusal, in the terms the model is told it in.
fn refusal(failure: ResponseFailure) -> FetchFailure {
    match failure.kind {
        ResponseFailureKind::NonSuccessStatus => FetchFailure::NonSuccessStatus {
            status: failure.status,
            body: failure.body,
        },
        ResponseFailureKind::UnexpectedContentEncoding => FetchFailure::UnexpectedContentEncoding {
            status: failure.status,
            content_encoding: failure
                .content_encoding
                .as_deref()
                .map(String::from_utf8_lossy)
                .unwrap_or_default()
                .into_owned(),
        },
    }
}

fn refused(url: &str, failure: &FetchFailure) -> ToolError {
    ToolError::Failed(failure_body(url, failure))
}

/// The name a store failure is reported under.
const fn store_failure_name(error: &StoreError) -> &'static str {
    match error {
        StoreError::Corrupt => "CorruptArtifactStore",
        StoreError::NotFound => "ArtifactNotFound",
        StoreError::Refused(ArtifactError::InvalidHandle) => "InvalidArtifactHandle",
        StoreError::Refused(ArtifactError::QuotaExceeded) => "ArtifactQuotaExceeded",
        StoreError::Refused(ArtifactError::FileCapExceeded) => "ArtifactFileCapExceeded",
        StoreError::Durable(_) => "ArtifactWriteFailed",
        StoreError::Host(_) => "ArtifactStoreUnreadable",
    }
}

fn tool_name() -> ToolName {
    const { ToolName::from_static("web_fetch") }
}

#[cfg(test)]
mod tests;
