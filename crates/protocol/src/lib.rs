//! The `kitling.cli/1` protocol: how an agent CLI talks to a Kitling library.
//!
//! # Transport
//!
//! Messages are NDJSON: one compact JSON object per line, UTF-8, terminated by `\n`. A frame
//! larger than the negotiated maximum ([`framing::DEFAULT_MAX_FRAME_BYTES`] by default) is
//! rejected before it is buffered in full. See [`framing::read_frame`] and
//! [`framing::write_frame`].
//!
//! # Handshake
//!
//! The client's first frame is a [`framing::Hello`]:
//!
//! ```json
//! {"schema":"kitling.cli/1","protocol":{"min":1,"max":1},"actor":"cli:kitling"}
//! ```
//!
//! An optional `library` field names the absolute root of the Library the session addresses; a
//! host that does not serve it answers `app_unavailable`.
//!
//! The server answers with a [`response::Response`] whose `data` is a [`framing::Welcome`]
//! naming the highest common version, or a `usage` error when the ranges do not overlap. The
//! actor is `cli:<name>` or `agent:<name>`; it defaults to `cli:unknown`, and `app` is refused
//! (only the in-process app acts as `app`). It is recorded on every operation-ledger row the
//! session writes. A request may narrow it with its own `actor` field.
//!
//! # Requests
//!
//! Every request is a [`request::RequestEnvelope`]: `schema`, an optional `actor`, and an
//! `op` tag selecting one [`request::Request`] variant, whose fields sit beside the tag:
//!
//! ```json
//! {"schema":"kitling.cli/1","op":"resource_get","kind":"skill","selector":"code-review"}
//! ```
//!
//! Resources are addressed by `kind` plus a `selector`: an id, then a slug, then a
//! case-insensitive display name. A selector matching several Resources fails with
//! `ambiguous` and lists the candidates in `data`; no match fails with `not_found`.
//!
//! Writes that change existing state carry `if_match`, the `etag` from an earlier response:
//! `<head_revision>@<bundle_digest>` (or a bare head revision) for Resources,
//! `<digest>@<updated_at>` for Prompts and Context Documents, and `<updated_at>` for Context
//! Collections. Updates and deletes require it; a stale value fails with `conflict`.
//! `resource_create` accepts an `idempotency_key` so a retried create never duplicates.
//!
//! Delivery is previewed, then written: `resource_delivery_preview` returns the changes and an
//! `expected_target_fingerprint`, and `resource_deliver` writes only while the Target still
//! matches it, never replacing a file Kitling did not write. `resource_delete` and
//! `resource_delivery_remove` are previewed with `resource_delete_preview` and
//! `resource_delivery_remove_preview`.
//!
//! [`request::Request::into_engine`] turns a request into an [`request::EngineRequest`]: a
//! direct engine command, or a selector resolution followed by a
//! [`request::ResolvedAction`] and, for plans, a [`request::FollowUp`].
//!
//! # Responses
//!
//! Every reply is a [`response::Response`]:
//!
//! ```json
//! {"schema":"kitling.cli/1","ok":true,"data":{...},"etag":"rev-1@sha256:...","error":null}
//! ```
//!
//! `data` holds one of the explicit `snake_case` DTOs in [`response`]; engine and domain types
//! never appear on the wire directly except the opaque install `plan` document. Failures set
//! `ok: false` and `error: {code, message}`; [`response::ErrorCode::exit_code`] gives the
//! process exit status:
//!
//! | exit | codes |
//! |------|-------|
//! | 0 | success |
//! | 1 | `internal` |
//! | 2 | `usage`, `ambiguous` |
//! | 3 | `not_found` |
//! | 4 | `conflict` (precondition, stale generation, reused idempotency key) |
//! | 5 | `busy` (queue full, locked, cancelled) |
//! | 6 | `recovery_required` |
//! | 7 | `approval_required`, `approval_denied`, `setup_required` |
//! | 8 | `app_unavailable` |

pub mod evals;
pub mod framing;
pub mod install_preview;
pub mod install_target;
pub mod request;
pub mod request_op;
pub mod response;
pub mod sources;

/// The schema identifier carried by every message of this protocol.
pub const SCHEMA: &str = "kitling.cli/1";

pub const PROTOCOL_VERSION: u32 = 1;
