use std::{collections::HashMap, num::NonZeroU64, sync::Arc};

use checkout_verification::provider::Process;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Mutex,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Payment {
    order: String,
    attempt: String,
    amount_minor: u64,
    currency: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    operation: String,
    request_id: String,
    payment: Payment,
    effect_key: String,
    authorization_id: Option<String>,
    deadline: u64,
}

#[derive(Debug, Clone, Serialize)]
struct Callback {
    result: String,
    request_id: String,
    payment: Payment,
    provider_reference: String,
}

#[derive(Clone)]
struct ReferenceProvider {
    signing_key: SigningKey,
    effects: Arc<Mutex<HashMap<String, Callback>>>,
}

fn effect_key(payment: &Payment, operation: &str) -> String {
    let input = format!(
        "checkout/v1/{}/{}/{}",
        payment.order, payment.attempt, operation
    );
    Sha256::digest(input.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn signature_hex(signature: &Signature) -> String {
    signature
        .to_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn parse_signature(value: &str) -> Result<Signature> {
    if value.len() != 128 {
        return Err("invalid signature length".into());
    }
    let mut bytes = [0; 64];
    for (index, chunk) in value.as_bytes().chunks_exact(2).enumerate() {
        bytes[index] = u8::from_str_radix(std::str::from_utf8(chunk)?, 16)?;
    }
    Ok(Signature::from_bytes(&bytes))
}

async fn read_http_body(stream: &mut TcpStream) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let header_end = loop {
        let mut chunk = [0; 1024];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err("connection closed before HTTP headers".into());
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(index) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
        if bytes.len() > 16 * 1024 {
            return Err("HTTP headers exceed the reference limit".into());
        }
    };
    let headers = std::str::from_utf8(&bytes[..header_end])?;
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("Content-Length:"))
        .ok_or("missing content length")?
        .trim()
        .parse::<usize>()?;
    while bytes.len() - header_end < length {
        let mut chunk = [0; 1024];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err("connection closed before HTTP body".into());
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    Ok(bytes[header_end..header_end + length].to_vec())
}

async fn read_http_response(stream: &mut TcpStream) -> Result<(Vec<u8>, Signature)> {
    let mut bytes = Vec::new();
    let header_end = loop {
        let mut chunk = [0; 1024];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err("connection closed before HTTP response".into());
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(index) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
    };
    let headers = std::str::from_utf8(&bytes[..header_end])?;
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("Content-Length:"))
        .ok_or("missing response content length")?
        .trim()
        .parse::<usize>()?;
    let signature = headers
        .lines()
        .find_map(|line| line.strip_prefix("X-Checkout-Signature:"))
        .ok_or("missing provider signature")?
        .trim()
        .to_owned();
    while bytes.len() - header_end < length {
        let mut chunk = [0; 1024];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err("connection closed before response body".into());
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    Ok((
        bytes[header_end..header_end + length].to_vec(),
        parse_signature(&signature)?,
    ))
}

async fn handle(mut stream: TcpStream, provider: ReferenceProvider) -> Result<()> {
    let body = read_http_body(&mut stream).await?;
    let request: Request = serde_json::from_slice(&body)?;
    let operation = request
        .operation
        .strip_prefix("checkout.")
        .and_then(|value| value.strip_suffix(".v1"))
        .ok_or("invalid operation")?;
    if !matches!(operation, "authorize" | "capture") {
        return Err("unsupported operation".into());
    }
    if request.deadline == 0 {
        return Err("expired request".into());
    }
    let expected_key = effect_key(&request.payment, operation);
    if request.effect_key != expected_key {
        return Err("effect key mismatch".into());
    }
    if operation == "capture" {
        let authorization_key = effect_key(&request.payment, "authorize");
        let expected_reference = format!("provider-{}", &authorization_key[..16]);
        if request.authorization_id.as_deref() != Some(expected_reference.as_str()) {
            return Err("capture lacks the retained authorization reference".into());
        }
    }
    let mut effects = provider.effects.lock().await;
    let callback = effects
        .entry(request.effect_key.clone())
        .or_insert_with(|| Callback {
            result: format!("checkout.{}.v1", if operation == "authorize" {
                "authorized"
            } else {
                "captured"
            }),
            request_id: request.request_id,
            payment: request.payment,
            provider_reference: format!("provider-{}", &expected_key[..16]),
        })
        .clone();
    let response_body = serde_json::to_vec(&callback)?;
    let signature = provider.signing_key.sign(&response_body);
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Checkout-Signature: {}\r\nConnection: close\r\n\r\n",
        response_body.len(),
        signature_hex(&signature)
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(&response_body).await?;
    Ok(())
}

async fn serve(listener: TcpListener, provider: ReferenceProvider) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            break;
        };
        let provider = provider.clone();
        tokio::spawn(async move {
            let _ = handle(stream, provider).await;
        });
    }
}

async fn call(address: std::net::SocketAddr, request: &checkout_verification::provider::Request) -> Result<(Vec<u8>, Signature)> {
    let body = serde_json::to_vec(request)?;
    let wire: Value = serde_json::from_slice(&body)?;
    let operation = wire["operation"]
        .as_str()
        .ok_or("missing operation")?;
    let path = if operation == "checkout.authorize.v1" {
        "/v1/checkout/authorize"
    } else {
        "/v1/checkout/capture"
    };
    let mut stream = TcpStream::connect(address).await?;
    let header = format!(
        "POST {path} HTTP/1.1\r\nHost: reference-provider\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(&body).await?;
    read_http_response(&mut stream).await
}

#[tokio::test]
async fn real_reference_provider_round_trip_is_idempotent() -> Result<()> {
    let signing_key = SigningKey::from_bytes(&[7; 32]);
    let verifying_key: VerifyingKey = signing_key.verifying_key();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = listener.local_addr()?;
    let provider = ReferenceProvider {
        signing_key,
        effects: Arc::new(Mutex::new(HashMap::new())),
    };
    let server = tokio::spawn(serve(listener, provider));

    let (mut process, _, authorize) = Process::start(
        "order-1",
        "attempt-1",
        NonZeroU64::new(1999).unwrap(),
        "USD",
        verifying_key,
        10,
        NonZeroU64::new(5).unwrap(),
    )?;
    let (body, signature) = call(address, &authorize).await?;
    process.callback(&body, &signature)?;
    let (duplicate, duplicate_signature) = call(address, &authorize).await?;
    assert_eq!(body, duplicate);
    assert_eq!(signature.to_bytes(), duplicate_signature.to_bytes());
    let capture = process.request_capture(NonZeroU64::new(5).unwrap())?;
    let (body, signature) = call(address, &capture).await?;
    process.callback(&body, &signature)?;
    assert_eq!(process.state(), checkout_verification::State::Captured);
    server.abort();
    Ok(())
}
