//! The Files service (ADR#0108): the command and query host, the import
//! worker and the sweeper, over NATS JetStream.
//!
//! # `GetFileImport` client contract
//!
//! `trogonai.files.imports.v1alpha1.GetFileImport` is served on
//! `files.{kind}.{id}.FileImportService.GetFileImport`, where `{kind}.{id}`
//! is the caller's service principal, the same principal positions
//! [ADR#0082](../../../../../docs/adr/0082-bus-principal-from-subject-and-edge-proof-of-possession.md)
//! defines for the decider host. Board's service principal calls it as, for
//! example, `files.service.board.FileImportService.GetFileImport`. The host
//! subscribes on `files.*.*.FileImportService.GetFileImport`.
//!
//! The request payload is a protobuf `GetFileImportRequest` with
//! `file_import_id` and `requester_ref`, and `Content-Type:
//! application/protobuf`. An absent content type is accepted; any other
//! content type is rejected. The requester must already be in the import's
//! requester set.
//!
//! A success reply has no `Nats-Service-Error-Code` header and carries a
//! `GetFileImportResponse`: the `file_import_id`, `latest_attempt`, and a
//! `status` whose kind is `pending`, `stored`, or `failed`. Pending names
//! whether a worker started the attempt; stored carries the claim check,
//! size, media type and stored time; failed carries the failure reason and
//! whether a retry can succeed. Only the latest attempt is answered.
//!
//! Every other reply carries one complete `google.rpc.Status` body and the
//! `Nats-Service-Error-Code` and `Nats-Service-Error` headers. The stable
//! `ErrorInfo.reason` values are:
//!
//! | `google.rpc.Code` | `ErrorInfo.reason` | Meaning |
//! | --- | --- | --- |
//! | `UNAUTHENTICATED` | `PRINCIPAL_MISSING` | The subject did not name a principal. |
//! | `PERMISSION_DENIED` | `PRINCIPAL_UNAUTHORIZED` | The principal is not Board's service principal. |
//! | `INVALID_ARGUMENT` | `QUERY_REQUEST_MALFORMED` | The content type, payload, or required fields are invalid. |
//! | `NOT_FOUND` | `FILE_IMPORT_NOT_FOUND` | The import does not exist, or the requester is not in its requester set. Both answer the same. |
//! | `UNAVAILABLE` | `STORAGE_UNAVAILABLE` | The Files stream could not be read; retry. |
//! | `INTERNAL` | `HOST_INTERNAL` | The host failed its own invariant. |
//!
//! The answer is read from the import's stream at its current position through
//! `StreamRead::read_stream`, never from a decider reply, a projection, or a
//! direct/mirror read. The Files events stream enables neither `allow_direct`
//! nor `mirror_direct`, so the answer cannot come from a replica behind the
//! stream.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

pub mod client;
pub mod constants;
pub mod fetcher;
pub mod host;
pub mod last_delivery;
pub mod lifecycle;
pub mod reader;
pub mod redelivery;
pub mod refusal;
pub mod reply;
pub mod serve;
pub mod strict_store;
pub mod subjects;
pub mod sweeper;
pub mod topology;
pub mod wire;
pub mod worker;
