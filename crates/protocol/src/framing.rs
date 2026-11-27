//! NDJSON framing and the session handshake.

use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{PROTOCOL_VERSION, SCHEMA};

/// Default maximum size of one frame in bytes, excluding the trailing newline.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// A frame that could not be read or written.
#[derive(Debug)]
pub enum FrameError {
    /// The underlying stream failed.
    Io(std::io::Error),
    /// The frame exceeded the maximum size.
    TooLarge {
        /// The configured maximum in bytes.
        max_bytes: usize,
    },
    /// The frame was not valid JSON for the expected message.
    Json(serde_json::Error),
    /// The stream ended in the middle of a frame.
    Truncated,
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "frame i/o failed: {error}"),
            Self::TooLarge { max_bytes } => {
                write!(formatter, "frame exceeds the {max_bytes}-byte limit")
            }
            Self::Json(error) => write!(formatter, "frame is not a valid message: {error}"),
            Self::Truncated => formatter.write_str("stream ended inside a frame"),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::TooLarge { .. } | Self::Truncated => None,
        }
    }
}

/// Reads one newline-terminated frame. Returns `None` at a clean end of stream.
///
/// Blank lines are skipped. At most `max_bytes + 1` bytes are buffered per frame.
///
/// # Errors
///
/// Returns [`FrameError`] for I/O failures, oversized or truncated frames, and invalid JSON.
pub fn read_frame<R: BufRead, T: DeserializeOwned>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<T>, FrameError> {
    loop {
        let mut line = Vec::new();
        let limit = u64::try_from(max_bytes.saturating_add(2)).unwrap_or(u64::MAX);
        let read = std::io::Read::take(&mut *reader, limit)
            .read_until(b'\n', &mut line)
            .map_err(FrameError::Io)?;
        if read == 0 {
            return Ok(None);
        }
        let terminated = line.last() == Some(&b'\n');
        if terminated {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
        }
        if line.len() > max_bytes {
            return Err(FrameError::TooLarge { max_bytes });
        }
        if !terminated {
            return Err(FrameError::Truncated);
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        return serde_json::from_slice(&line)
            .map(Some)
            .map_err(FrameError::Json);
    }
}

/// Writes one compact frame followed by `\n` and flushes.
///
/// # Errors
///
/// Returns [`FrameError`] when the value cannot be encoded, exceeds `max_bytes`, or the write
/// fails.
pub fn write_frame<W: Write, T: Serialize>(
    writer: &mut W,
    value: &T,
    max_bytes: usize,
) -> Result<(), FrameError> {
    let mut encoded = serde_json::to_vec(value).map_err(FrameError::Json)?;
    if encoded.len() > max_bytes {
        return Err(FrameError::TooLarge { max_bytes });
    }
    encoded.push(b'\n');
    writer.write_all(&encoded).map_err(FrameError::Io)?;
    writer.flush().map_err(FrameError::Io)
}

/// An inclusive range of protocol versions.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProtocolRange {
    /// Lowest supported version.
    pub min: u32,
    /// Highest supported version.
    pub max: u32,
}

impl ProtocolRange {
    /// The versions this crate implements.
    #[must_use]
    pub const fn supported() -> Self {
        Self {
            min: PROTOCOL_VERSION,
            max: PROTOCOL_VERSION,
        }
    }

    /// Returns the highest version both ranges support.
    #[must_use]
    pub fn negotiate(self, other: Self) -> Option<u32> {
        let low = self.min.max(other.min);
        let high = self.max.min(other.max);
        (low <= high).then_some(high)
    }
}

/// The client's opening frame.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Hello {
    /// Always [`SCHEMA`].
    pub schema: String,
    /// Versions the client can speak.
    pub protocol: ProtocolRange,
    /// Session actor: `cli:<name>` or `agent:<name>`; `cli:unknown` when absent. `app` is
    /// refused: only the in-process Kitling app acts as the app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// Absolute root of the Library the session addresses; the host's current Library when
    /// absent. A host that does not serve this Library answers `app_unavailable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<String>,
}

impl Hello {
    /// A hello for this crate's versions on behalf of `actor`.
    #[must_use]
    pub fn new(actor: Option<String>) -> Self {
        Self {
            schema: SCHEMA.to_owned(),
            protocol: ProtocolRange::supported(),
            actor,
            library: None,
        }
    }
}

/// The server's reply data to an accepted [`Hello`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Welcome {
    /// The negotiated version.
    pub protocol: u32,
    /// The session actor in wire form.
    pub actor: String,
}

/// Accepts or rejects a hello, returning the negotiated welcome and the session actor.
///
/// # Errors
///
/// Returns a `usage` error for a foreign schema, disjoint version ranges, or an invalid or `app`
/// actor.
pub fn accept_hello(
    hello: &Hello,
) -> Result<(Welcome, engine::operation::Actor), crate::response::ErrorBody> {
    use crate::response::{ErrorBody, ErrorCode};
    if hello.schema != SCHEMA {
        return Err(ErrorBody::new(
            ErrorCode::Usage,
            format!("unsupported schema {:?}; expected {SCHEMA}", hello.schema),
        ));
    }
    let Some(protocol) = ProtocolRange::supported().negotiate(hello.protocol) else {
        return Err(ErrorBody::new(
            ErrorCode::Usage,
            format!(
                "no common protocol version: client {}..={}, server {PROTOCOL_VERSION}",
                hello.protocol.min, hello.protocol.max
            ),
        ));
    };
    let actor = crate::request::parse_client_actor(hello.actor.as_deref())?;
    Ok((
        Welcome {
            protocol,
            actor: actor.as_str().to_owned(),
        },
        actor,
    ))
}
