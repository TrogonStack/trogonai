wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/http-tool",
    generate_all,
});

use exports::trogonstack::trogonai_tool::tool::Guest;
use trogonstack::trogonai_invocation::invocation_context::{Invocation, ToolAuthority};
use trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, CallRequest, Definition, LabelArgKind, Outcome, PermissionTarget,
    Presentation, Risk,
};
use wasi::http::client;
use wasi::http::types::{ErrorCode, Fields, Method, Request, Response, Scheme};

use crate::constants::{
    DESCRIPTION, MAX_BODY_BYTES, MAX_URL_BYTES, NAME, PREAMBLE, READ_CHUNK_BYTES, RESULT_NOTICE, SCHEMA,
};
use serde_json::Value;

pub struct Component;

impl Guest for Component {
    fn describe() -> Definition {
        Definition {
            name: NAME.to_owned(),
            description: DESCRIPTION.to_owned(),
            input_schema_json: SCHEMA.to_owned(),
            risk: Risk::ReadOnly,
            approval_policy: ApprovalPolicy::Standard,
            permission_target: PermissionTarget::ToolName,
            requires_approval: false,
            available: true,
            provider_executed: false,
            runs_in_parallel: false,
            execution_policy: None,
            advertised: false,
            guidance: Some(DESCRIPTION.to_owned()),
            presentation: Presentation {
                activity: ActivityKind::Read,
                action_label: "Fetching".to_owned(),
                completed_action_label: "Fetched".to_owned(),
                label_arg_kind: LabelArgKind::Url,
                label_arg_default: "url".to_owned(),
            },
            file_mutation: None,
        }
    }

    async fn call(context: Invocation, authority: ToolAuthority, request: CallRequest) -> Result<Outcome, CallError> {
        if !authority.valid() {
            return Err(CallError::Denied("tool authority was already consumed".to_owned()));
        }
        if authority.tool().value != NAME || request.name != NAME {
            return Err(CallError::Unsupported(format!(
                "this component only implements `{NAME}`"
            )));
        }
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }
        let target = parse_input(&request.input_json)?;
        let max_result_bytes = usize::try_from(context.info().limits.max_result_bytes).unwrap_or(usize::MAX);

        let page = match fetch(&target).await {
            Ok(page) => page,
            Err(_) if context.cancelled() => return Err(CallError::Cancelled),
            Err(error) => return Err(fetch_error(&error)),
        };
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }
        Ok(Outcome {
            content: report(&target, &page, max_result_bytes),
            images: Vec::new(),
            is_error: page.status >= 400,
            touched_paths: Vec::new(),
            coverage: None,
            read: None,
            observations: None,
        })
    }
}

struct Target {
    url: String,
    scheme: Scheme,
    authority: String,
    path_with_query: String,
}

struct Page {
    status: u16,
    mime_type: String,
    location: Option<String>,
    body: Vec<u8>,
    truncated: bool,
}

enum FetchError {
    Request(ErrorCode),
    Body(ErrorCode),
    Malformed,
}

fn invalid(message: &str) -> CallError {
    CallError::InvalidArguments(message.to_owned())
}

fn parse_input(input_json: &str) -> Result<Target, CallError> {
    let input: Value =
        serde_json::from_str(input_json).map_err(|error| CallError::InvalidArguments(error.to_string()))?;
    let object = input
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    if object.keys().any(|key| key != "url") {
        return Err(invalid("only `url` is accepted"));
    }
    let raw = object
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .ok_or_else(|| invalid("url must be a non-empty string"))?;
    parse_url(raw)
}

fn parse_url(raw: &str) -> Result<Target, CallError> {
    if raw.len() > MAX_URL_BYTES {
        return Err(invalid("the url is too long"));
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid("the url contains whitespace or control characters"));
    }
    let (scheme, rest) = if let Some(rest) = strip_scheme(raw, "https://") {
        (Scheme::Https, rest)
    } else if let Some(rest) = strip_scheme(raw, "http://") {
        (Scheme::Http, rest)
    } else {
        return Err(invalid("only http and https urls can be fetched"));
    };
    let rest = rest.split('#').next().unwrap_or_default();
    let split = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(split);
    if authority.is_empty() {
        return Err(invalid("the url has no host"));
    }
    if authority.contains('@') {
        return Err(invalid("the url carries credentials"));
    }
    let path_with_query = if tail.is_empty() {
        "/".to_owned()
    } else if tail.starts_with('?') {
        format!("/{tail}")
    } else {
        tail.to_owned()
    };
    Ok(Target {
        url: raw.to_owned(),
        scheme,
        authority: authority.to_owned(),
        path_with_query,
    })
}

fn strip_scheme<'a>(raw: &'a str, prefix: &str) -> Option<&'a str> {
    let head = raw.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &raw[prefix.len()..])
}

async fn fetch(target: &Target) -> Result<Page, FetchError> {
    let headers = Fields::from_list(&[
        ("user-agent".to_owned(), b"trogonai-web-fetch".to_vec()),
        (
            "accept".to_owned(),
            b"text/html, text/plain, application/json;q=0.9, */*;q=0.1".to_vec(),
        ),
    ])
    .map_err(|_| FetchError::Malformed)?;
    let (_trailers_writer, trailers) = wit_future::new(|| Ok(None));
    let (request, _completion) = Request::new(headers, None, trailers, None);
    request.set_method(&Method::Get).map_err(|()| FetchError::Malformed)?;
    request
        .set_scheme(Some(&target.scheme))
        .map_err(|()| FetchError::Malformed)?;
    request
        .set_authority(Some(&target.authority))
        .map_err(|()| FetchError::Malformed)?;
    request
        .set_path_with_query(Some(&target.path_with_query))
        .map_err(|()| FetchError::Malformed)?;

    let response = client::send(request).await.map_err(FetchError::Request)?;
    let status = response.get_status_code();
    let response_headers = response.get_headers();
    let mime_type = first_header(&response_headers, "content-type")
        .map(|value| value.split(';').next().unwrap_or_default().trim().to_ascii_lowercase())
        .unwrap_or_default();
    let location = first_header(&response_headers, "location");
    drop(response_headers);

    let (_completion_writer, completion) = wit_future::new(|| Ok(()));
    let (mut stream, trailers) = Response::consume_body(response, completion);
    let mut body: Vec<u8> = Vec::new();
    let mut complete = false;
    while body.len() <= MAX_BODY_BYTES {
        let (result, chunk) = stream.read(Vec::with_capacity(READ_CHUNK_BYTES)).await;
        body.extend_from_slice(&chunk);
        if matches!(result, wit_bindgen::StreamResult::Dropped) {
            complete = true;
            break;
        }
    }
    let truncated = body.len() > MAX_BODY_BYTES;
    body.truncate(MAX_BODY_BYTES);
    drop(stream);
    if complete {
        trailers.await.map_err(FetchError::Body)?;
    }
    Ok(Page {
        status,
        mime_type,
        location,
        body,
        truncated,
    })
}

fn first_header(headers: &Fields, name: &str) -> Option<String> {
    headers
        .get(name)
        .into_iter()
        .next()
        .map(|value| String::from_utf8_lossy(&value).into_owned())
}

fn is_text(page: &Page) -> bool {
    let mime = page.mime_type.as_str();
    if mime.is_empty() {
        return !page.body.iter().take(1024).any(|byte| *byte == 0);
    }
    mime.starts_with("text/")
        || mime.ends_with("json")
        || mime.ends_with("xml")
        || mime.ends_with("javascript")
        || mime.ends_with("yaml")
        || mime == "application/x-www-form-urlencoded"
}

fn report(target: &Target, page: &Page, max_result_bytes: usize) -> String {
    let mut header = String::from(PREAMBLE);
    header.push_str(&format!(
        "<url>{}</url>\n<status>{}</status>\n<mime_type>{}</mime_type>\n",
        target.url,
        page.status,
        if page.mime_type.is_empty() {
            "unknown"
        } else {
            page.mime_type.as_str()
        }
    ));
    if let Some(location) = page.location.as_ref().filter(|_| (300..400).contains(&page.status)) {
        header.push_str(&format!("<redirect>{location}</redirect>\n"));
        return fit_whole(header, max_result_bytes);
    }
    if !is_text(page) {
        header.push_str(&format!("<binary_bytes>{}</binary_bytes>\n", page.body.len()));
        return fit_whole(header, max_result_bytes);
    }
    if page.truncated {
        header.push_str(&format!(
            "<truncated>the response was cut at {MAX_BODY_BYTES} bytes</truncated>\n"
        ));
    }
    header.push_str("<content>\n");
    const CLOSING: &str = "\n</content>";
    let room = max_result_bytes.saturating_sub(header.len() + CLOSING.len() + RESULT_NOTICE.len());
    let text = String::from_utf8_lossy(&page.body);
    let mut end = text.len().min(room);
    let cut = end < text.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    header.push_str(&text[..end]);
    if cut {
        header.push_str(RESULT_NOTICE);
    }
    header.push_str(CLOSING);
    fit_whole(header, max_result_bytes)
}

fn fit_whole(mut output: String, cap: usize) -> String {
    if output.len() > cap {
        let mut end = cap;
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        output.truncate(end);
    }
    output
}

fn fetch_error(error: &FetchError) -> CallError {
    match error {
        FetchError::Request(ErrorCode::HttpRequestDenied) => CallError::Denied(
            "the host does not allow this request: the host, scheme, or method is not granted".to_owned(),
        ),
        FetchError::Request(ErrorCode::HttpProtocolError) => {
            CallError::Denied("the host does not allow this request: the scheme is not granted".to_owned())
        }
        FetchError::Request(code) => CallError::Failed(format!("the request failed: {code:?}")),
        FetchError::Body(code) => CallError::Failed(format!("the response could not be read in full: {code:?}")),
        FetchError::Malformed => CallError::InvalidArguments("the url could not be turned into a request".to_owned()),
    }
}

export!(Component);
