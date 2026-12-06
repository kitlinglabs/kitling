//! NDJSON framing and the session handshake.

use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{PROTOCOL_VERSION, SCHEMA};

pub const DEFAULT_MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame i/o failed: {0}")]
    Io(#[source] std::io::Error),
    #[error("frame exceeds the {max_bytes}-byte limit")]
    TooLarge { max_bytes: usize },
    #[error("frame is not a valid message: {0}")]
    Json(#[source] serde_json::Error),
    #[error("stream ended inside a frame")]
    Truncated,
}

/// Reads one newline-terminated frame. Returns `None` at a clean end of stream.
///
/// Blank lines are skipped. At most `max_bytes + 1` bytes are buffered per frame.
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

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProtocolRange {
    pub min: u32,
    pub max: u32,
}

impl ProtocolRange {
    #[must_use]
    pub const fn supported() -> Self {
        Self {
            min: PROTOCOL_VERSION,
            max: PROTOCOL_VERSION,
        }
    }

    #[must_use]
    pub fn negotiate(self, other: Self) -> Option<u32> {
        let low = self.min.max(other.min);
        let high = self.max.min(other.max);
        (low <= high).then_some(high)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Hello {
    /// Always [`SCHEMA`].
    pub schema: String,
    pub protocol: ProtocolRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<String>,
}

impl Hello {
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Welcome {
    pub protocol: u32,
    pub actor: String,
}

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
