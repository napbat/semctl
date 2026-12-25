//! Attach and control messages for one local daemon connection.
//!
//! The client and the daemon exchange one line of JSON in each direction
//! before the connection carries Model Context Protocol (MCP) traffic. Each
//! line is UTF-8 and ends with one newline byte.
//!
//! Both sides are asynchronous. The daemon serves its connections on Tokio,
//! and the client role builds a small current-thread runtime, because a
//! Windows named pipe must be opened for overlapped input and output.
//!
//! Every reader here reads one byte at a time and stops at the first newline
//! byte. It must not buffer past that byte: the bytes that follow the
//! handshake belong to the MCP stream, and a buffered remainder would be lost.
//! A handshake line is short, so the cost of the byte loop is not material.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::code::service::CodeExecution;
use crate::query::ToolErrorWire;

/// Wire version of the attach and control messages.
pub(crate) const PROTOCOL: u32 = 1;

/// Largest handshake line, including the terminating newline byte.
///
/// A handshake line arrives from a peer, so the bound is tight: it decides how
/// much a connection can make this process allocate before it is trusted.
pub(crate) const MAX_LINE_BYTES: usize = 64 * 1024;

/// Largest control answer, including the terminating newline byte.
///
/// A control answer is the other direction: this daemon builds it for a client
/// that already reached this endpoint, and its size grows with the number of
/// checkouts the daemon keeps in sync. One checkout costs a few hundred bytes,
/// so the handshake bound would cut the answer off at a few hundred checkouts,
/// well inside the scale this daemon serves. The bound stays finite so a
/// client still refuses an answer that cannot be a status line.
pub(crate) const MAX_ANSWER_BYTES: usize = 8 * 1024 * 1024;

/// Longest time one handshake exchange may take.
pub(crate) const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(5);

/// Longest time a client waits for the daemon's attach answer.
///
/// Deliberately longer than [`EXCHANGE_TIMEOUT`]. The answer comes from a
/// daemon that may be absorbing a burst of simultaneous cold attaches, and a
/// client that gives up early either fails the session (`require`) or falls
/// back to a standalone server that forfeits the sharing the daemon exists
/// for. The five-second bound stays on every daemon-side read: that is the
/// protection against a silent connection, and a client writes its one
/// request line immediately.
pub(crate) const ATTACH_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// Message kinds a daemon accepts from a client.
const REQUEST_KINDS: &[&str] = &["attach", "status", "stop", "indexed_paths", "code"];

/// Message kinds a client accepts from a daemon.
const RESPONSE_KINDS: &[&str] = &["attached", "rejected"];

/// Message kinds a client accepts in answer to [`Request::Code`].
const CODE_ANSWER_KINDS: &[&str] = &["ok", "err", "rejected"];

/// A secret carried in the attach body.
///
/// The `Debug` output is redacted. A session token must not reach a log, a
/// trace field, or an error message.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Token(String);

impl Token {
    /// Wrap a secret value.
    pub(crate) fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Read the secret value. Call this only where the secret is used.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Token(redacted)")
    }
}

/// Per-connection invocation context the client sends to the daemon.
///
/// The daemon builds its session state from this body only. It must not read
/// its own process environment for any of these values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SessionRequest {
    /// Absolute working directory of the client process.
    pub(crate) cwd: PathBuf,
    /// Server URL override, from `--server` or `SEMCTX_SERVER`.
    #[serde(default)]
    pub(crate) server: Option<String>,
    /// Tenant override, from `--tenant` or `SEMCTX_TENANT`.
    #[serde(default)]
    pub(crate) tenant: Option<String>,
    /// Codebase pin, from `--codebase` or `SEMCTX_CODEBASE`.
    #[serde(default)]
    pub(crate) codebase: Option<String>,
    /// Invocation token, from `SEMCTX_TOKEN`. Absent means the stored login.
    #[serde(default)]
    pub(crate) token: Option<Token>,
    /// Resync interval override, from `SEMCTX_MCP_RESYNC_SECS`.
    #[serde(default)]
    pub(crate) resync_secs: Option<u64>,
    /// Call deadline in seconds, from `SEMCTX_TOOL_DEADLINE_SECS`. A client
    /// that predates the field omits it, which means the default deadline.
    #[serde(default)]
    pub(crate) tool_deadline_secs: Option<u64>,
    /// Whether this session wants the update note.
    pub(crate) update_check: bool,
    /// Optional offline JSON graph fixture path, from `SEMCTX_CODE_FIXTURE`.
    #[serde(default)]
    pub(crate) code_fixture: Option<PathBuf>,
    /// Optional simulated fixture round-trip delay in milliseconds, from
    /// `SEMCTX_CODE_SIMULATE_RTT_MS`.
    #[serde(default)]
    pub(crate) code_simulate_rtt_ms: u64,
}

/// The first line a client sends on a new connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Request {
    /// Start one MCP session over this connection.
    Attach {
        /// Wire version. Must equal [`PROTOCOL`].
        protocol: u32,
        /// Client package version, for diagnostics.
        version: String,
        /// Invocation context for the new session.
        session: Box<SessionRequest>,
    },
    /// Ask for one status line, then close.
    Status {
        /// Wire version. Must equal [`PROTOCOL`].
        protocol: u32,
    },
    /// Ask the daemon to drain and exit.
    Stop {
        /// Wire version. Must equal [`PROTOCOL`].
        protocol: u32,
    },
    /// Ask for the indexable files of one checkout that have one file name,
    /// from the scan cache of its coordinator. One [`IndexedPaths`] line
    /// answers, then the daemon closes.
    IndexedPaths {
        /// Wire version. Must equal [`PROTOCOL`].
        protocol: u32,
        /// The checkout root, as the client resolved it.
        root: PathBuf,
        /// The last path component to match, such as `lib.rs`.
        file_name: String,
    },
    /// Execute one `code` program in the shared daemon and answer with one
    /// [`CodeAnswer`] line, then close.
    Code {
        /// Wire version. Must equal [`PROTOCOL`].
        protocol: u32,
        /// Client package version, for diagnostics.
        version: String,
        /// Invocation context for the request.
        session: Box<SessionRequest>,
        /// TypeScript or JavaScript program source.
        js: String,
        /// Optional output token cap.
        #[serde(default)]
        budget: Option<u32>,
        /// Optional per-call codebase selector override.
        #[serde(default)]
        codebase: Option<String>,
    },
}

/// The answer to [`Request::IndexedPaths`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IndexedPaths {
    /// The matching checkout-relative paths, with `/` separators. `None` when
    /// the daemon has no scan of that checkout to answer from.
    pub(crate) paths: Option<Vec<String>>,
}

/// The single-line JSON answer to [`Request::Code`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum CodeAnswer {
    /// Execution succeeded and produced rendered output and metadata.
    Ok {
        /// Wire version. Must equal [`PROTOCOL`].
        protocol: u32,
        /// Daemon package version, for diagnostics.
        version: String,
        /// Rendered text, warnings, freshness, update notice, and metrics.
        execution: Box<CodeExecution>,
    },
    /// Execution failed with a typed tool error.
    Err {
        /// Wire version. Must equal [`PROTOCOL`].
        protocol: u32,
        /// Daemon package version, for diagnostics.
        version: String,
        /// Serializable tool error reconstructed on the client.
        error: ToolErrorWire,
    },
    /// The daemon refused the request before execution.
    Rejected {
        /// Wire version. Must equal [`PROTOCOL`].
        protocol: u32,
        /// Daemon package version, for diagnostics.
        version: String,
        /// Human-readable refusal reason carrying no secret.
        reason: String,
    },
}

impl CodeAnswer {
    /// Build a successful answer for [`Request::Code`].
    pub(crate) fn ok(version: impl Into<String>, execution: CodeExecution) -> Self {
        Self::Ok {
            protocol: PROTOCOL,
            version: version.into(),
            execution: Box::new(execution),
        }
    }

    /// Build a tool-error answer for [`Request::Code`].
    pub(crate) fn err(version: impl Into<String>, error: ToolErrorWire) -> Self {
        Self::Err {
            protocol: PROTOCOL,
            version: version.into(),
            error,
        }
    }

    /// Build a refused answer for [`Request::Code`].
    pub(crate) fn rejected(version: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::Rejected {
            protocol: PROTOCOL,
            version: version.into(),
            reason: reason.into(),
        }
    }
}

impl Request {
    /// Build an attach request for this build's version.
    pub(crate) fn attach(version: impl Into<String>, session: SessionRequest) -> Self {
        Self::Attach {
            protocol: PROTOCOL,
            version: version.into(),
            session: Box::new(session),
        }
    }

    /// Build a status request.
    pub(crate) fn status() -> Self {
        Self::Status { protocol: PROTOCOL }
    }

    /// Build a stop request.
    pub(crate) fn stop() -> Self {
        Self::Stop { protocol: PROTOCOL }
    }

    /// Build an indexed-path request.
    pub(crate) fn indexed_paths(root: PathBuf, file_name: impl Into<String>) -> Self {
        Self::IndexedPaths {
            protocol: PROTOCOL,
            root,
            file_name: file_name.into(),
        }
    }

    /// Build a one-shot `code` execution request for this build's version.
    pub(crate) fn code(
        version: impl Into<String>,
        session: SessionRequest,
        js: String,
        budget: Option<u32>,
        codebase: Option<String>,
    ) -> Self {
        Self::Code {
            protocol: PROTOCOL,
            version: version.into(),
            session: Box::new(session),
            js,
            budget,
            codebase,
        }
    }
}

/// The first line a daemon sends in answer to a [`Request`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Response {
    /// The session is open. Every later byte is MCP traffic.
    Attached {
        /// Wire version. Must equal [`PROTOCOL`].
        protocol: u32,
        /// Daemon package version, for diagnostics.
        version: String,
        /// Opaque session identifier, for status output and logs.
        session_id: String,
    },
    /// The daemon refused the request and closes the connection.
    Rejected {
        /// Wire version. Must equal [`PROTOCOL`].
        protocol: u32,
        /// Daemon package version, for diagnostics.
        version: String,
        /// Reason text, safe to show to a person. It carries no secret.
        reason: String,
    },
}

impl Response {
    /// Build an accepted answer.
    pub(crate) fn attached(version: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self::Attached {
            protocol: PROTOCOL,
            version: version.into(),
            session_id: session_id.into(),
        }
    }

    /// Build a refused answer.
    pub(crate) fn rejected(version: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::Rejected {
            protocol: PROTOCOL,
            version: version.into(),
            reason: reason.into(),
        }
    }
}

/// Why one handshake line could not be exchanged or understood.
#[derive(Debug)]
pub(crate) enum HandshakeError {
    /// The transport failed.
    Transport(io::Error),
    /// The peer closed the connection before it sent a complete line.
    Closed,
    /// The exchange did not finish inside [`EXCHANGE_TIMEOUT`].
    TimedOut,
    /// The line reached [`MAX_LINE_BYTES`] without a newline byte.
    LineTooLong,
    /// The line is not the JSON object this protocol defines.
    Malformed(String),
    /// The `kind` field names a message this build does not know.
    UnknownKind(String),
    /// The `protocol` field does not match [`PROTOCOL`].
    ProtocolMismatch {
        /// The version this build speaks.
        expected: u32,
        /// The version the peer sent.
        received: u32,
    },
}

impl fmt::Display for HandshakeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => write!(formatter, "handshake transport failed: {error}"),
            Self::Closed => formatter.write_str("peer closed the connection during the handshake"),
            Self::TimedOut => formatter.write_str("handshake did not finish in time"),
            Self::LineTooLong => write!(
                formatter,
                "handshake line is longer than {MAX_LINE_BYTES} bytes"
            ),
            Self::Malformed(detail) => write!(formatter, "handshake line is malformed: {detail}"),
            Self::UnknownKind(kind) => write!(formatter, "unknown handshake kind {kind:?}"),
            Self::ProtocolMismatch { expected, received } => write!(
                formatter,
                "handshake protocol {received} does not match {expected}"
            ),
        }
    }
}

impl std::error::Error for HandshakeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for HandshakeError {
    fn from(error: io::Error) -> Self {
        Self::Transport(error)
    }
}

/// Serialize one message as a complete line, including the newline byte.
#[cfg(test)]
fn encode<T: Serialize>(message: &T) -> Result<Vec<u8>, HandshakeError> {
    encode_bounded(message, MAX_LINE_BYTES)
}

/// Encode one message as a complete line, within `limit` bytes.
fn encode_bounded<T: Serialize>(message: &T, limit: usize) -> Result<Vec<u8>, HandshakeError> {
    let mut line = serde_json::to_vec(message)
        .map_err(|error| HandshakeError::Malformed(error.to_string()))?;
    if line.len() > limit - 1 {
        return Err(HandshakeError::LineTooLong);
    }
    line.push(b'\n');
    Ok(line)
}

/// Fields every handshake line carries, read before the body is trusted.
#[derive(Deserialize)]
struct Envelope {
    kind: String,
    protocol: u32,
}

/// Validate the envelope, then decode the body.
///
/// The envelope pass gives a typed error for an unknown `kind` and for a
/// protocol mismatch. Without it both cases would surface as one untyped
/// serde message.
fn decode<T: DeserializeOwned>(line: &[u8], known: &[&str]) -> Result<T, HandshakeError> {
    let envelope: Envelope = serde_json::from_slice(line)
        .map_err(|error| HandshakeError::Malformed(error.to_string()))?;
    if !known.contains(&envelope.kind.as_str()) {
        return Err(HandshakeError::UnknownKind(envelope.kind));
    }
    if envelope.protocol != PROTOCOL {
        return Err(HandshakeError::ProtocolMismatch {
            expected: PROTOCOL,
            received: envelope.protocol,
        });
    }
    serde_json::from_slice(line).map_err(|error| HandshakeError::Malformed(error.to_string()))
}

/// Decode one client-to-daemon line.
pub(crate) fn decode_request(line: &[u8]) -> Result<Request, HandshakeError> {
    decode(line, REQUEST_KINDS)
}

/// Decode one daemon-to-client line.
pub(crate) fn decode_response(line: &[u8]) -> Result<Response, HandshakeError> {
    decode(line, RESPONSE_KINDS)
}

/// Decode one daemon-to-client answer to [`Request::Code`].
pub(crate) fn decode_code_answer(line: &[u8]) -> Result<CodeAnswer, HandshakeError> {
    decode(line, CODE_ANSWER_KINDS)
}

/// Read one byte, or report the end of the stream.
async fn read_byte_async<R: AsyncRead + Unpin + ?Sized>(reader: &mut R) -> io::Result<Option<u8>> {
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte).await {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(byte[0])),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Read one line from an asynchronous stream, without the newline byte.
///
/// The whole read must finish inside [`EXCHANGE_TIMEOUT`].
pub(crate) async fn read_line_async<R: AsyncRead + Unpin + ?Sized>(
    reader: &mut R,
) -> Result<Vec<u8>, HandshakeError> {
    read_bounded(reader, MAX_LINE_BYTES).await
}

/// Read one control answer, which may be longer than a handshake line.
///
/// Nothing follows a control answer on that connection: the daemon closes it
/// after one answer. The byte loop is kept all the same, so one reader serves
/// both directions.
pub(crate) async fn read_answer_async<R: AsyncRead + Unpin + ?Sized>(
    reader: &mut R,
) -> Result<Vec<u8>, HandshakeError> {
    read_bounded(reader, MAX_ANSWER_BYTES).await
}

/// Read one `code` RPC answer, bounded by [`MAX_ANSWER_BYTES`] and `timeout`.
///
/// A `code` call can run up to the session's `tool_deadline` (up to 600 s),
/// so its read timeout follows the caller's deadline rather than
/// [`EXCHANGE_TIMEOUT`].
pub(crate) async fn read_code_answer_async<R: AsyncRead + Unpin + ?Sized>(
    reader: &mut R,
    timeout: Duration,
) -> Result<Vec<u8>, HandshakeError> {
    match tokio::time::timeout(timeout, read_line_unbounded(reader, MAX_ANSWER_BYTES)).await {
        Ok(result) => result,
        Err(_elapsed) => Err(HandshakeError::TimedOut),
    }
}

/// Read the daemon's attach answer, inside [`ATTACH_ANSWER_TIMEOUT`].
///
/// Client-side only. The line bound is the handshake bound; the wait is the
/// longer one, because the peer is a daemon that may be absorbing an attach
/// burst rather than a silent stranger.
pub(crate) async fn read_attach_answer_async<R: AsyncRead + Unpin + ?Sized>(
    reader: &mut R,
) -> Result<Vec<u8>, HandshakeError> {
    match tokio::time::timeout(
        ATTACH_ANSWER_TIMEOUT,
        read_line_unbounded(reader, MAX_LINE_BYTES),
    )
    .await
    {
        Ok(result) => result,
        Err(_elapsed) => Err(HandshakeError::TimedOut),
    }
}

/// Read one line of at most `limit` bytes, inside [`EXCHANGE_TIMEOUT`].
async fn read_bounded<R: AsyncRead + Unpin + ?Sized>(
    reader: &mut R,
    limit: usize,
) -> Result<Vec<u8>, HandshakeError> {
    match tokio::time::timeout(EXCHANGE_TIMEOUT, read_line_unbounded(reader, limit)).await {
        Ok(result) => result,
        Err(_elapsed) => Err(HandshakeError::TimedOut),
    }
}

/// The body of [`read_bounded`], without the timeout.
async fn read_line_unbounded<R: AsyncRead + Unpin + ?Sized>(
    reader: &mut R,
    limit: usize,
) -> Result<Vec<u8>, HandshakeError> {
    let mut line = Vec::new();
    loop {
        match read_byte_async(reader).await? {
            None => return Err(HandshakeError::Closed),
            Some(b'\n') => return Ok(line),
            Some(byte) => {
                if line.len() == limit - 1 {
                    return Err(HandshakeError::LineTooLong);
                }
                line.push(byte);
            }
        }
    }
}

/// Write one message as a complete line to an asynchronous stream.
///
/// The whole write must finish inside [`EXCHANGE_TIMEOUT`].
pub(crate) async fn write_line_async<W: AsyncWrite + Unpin + ?Sized, T: Serialize>(
    writer: &mut W,
    message: &T,
) -> Result<(), HandshakeError> {
    write_bounded(writer, message, MAX_LINE_BYTES).await
}

/// Write one control answer, which may be longer than a handshake line.
pub(crate) async fn write_answer_async<W: AsyncWrite + Unpin + ?Sized, T: Serialize>(
    writer: &mut W,
    message: &T,
) -> Result<(), HandshakeError> {
    write_bounded(writer, message, MAX_ANSWER_BYTES).await
}

/// Write one message as a complete line of at most `limit` bytes.
async fn write_bounded<W: AsyncWrite + Unpin + ?Sized, T: Serialize>(
    writer: &mut W,
    message: &T,
    limit: usize,
) -> Result<(), HandshakeError> {
    let line = encode_bounded(message, limit)?;
    let write = async {
        writer.write_all(&line).await?;
        writer.flush().await
    };
    match tokio::time::timeout(EXCHANGE_TIMEOUT, write).await {
        Ok(result) => result.map_err(HandshakeError::Transport),
        Err(_elapsed) => Err(HandshakeError::TimedOut),
    }
}

#[cfg(test)]
mod tests;
