use bytes::{Buf, BufMut, Bytes, BytesMut};
use thiserror::Error;

use crate::{Envelope, PROTOCOL_VERSION, is_version_compatible};

/// 4-byte big-endian `u32` payload length prefix.
pub const FRAME_HEADER_LEN: usize = 4;

/// Hard cap on wire frame payloads (1 MiB) to bound per-connection memory.
pub const MAX_FRAME_SIZE: usize = 1024 * 1024;

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("empty frame payload is not permitted")]
    EmptyFrame,
    #[error("frame payload size {actual} exceeds maximum {MAX_FRAME_SIZE} bytes")]
    FrameTooLarge { actual: usize },
    #[error("incompatible protocol version {remote} (expected {PROTOCOL_VERSION})")]
    IncompatibleVersion { remote: u16 },
    #[error("packet JSON codec error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Encodes `envelope` as `[u32 be length][UTF-8 JSON payload]`.
pub fn encode_frame(envelope: &Envelope) -> Result<Bytes, FrameError> {
    let payload = serde_json::to_vec(envelope)?;
    if payload.is_empty() {
        return Err(FrameError::EmptyFrame);
    }
    if payload.len() > MAX_FRAME_SIZE {
        return Err(FrameError::FrameTooLarge {
            actual: payload.len(),
        });
    }
    let payload_len = u32::try_from(payload.len()).map_err(|_| FrameError::FrameTooLarge {
        actual: payload.len(),
    })?;

    let mut buf = BytesMut::with_capacity(FRAME_HEADER_LEN + payload.len());
    buf.put_u32(payload_len);
    buf.put_slice(&payload);
    Ok(buf.freeze())
}

/// Decodes one complete frame from `src`, or returns `Ok(None)` if incomplete.
///
/// Length bounds are checked before reserving buffer capacity so a malicious
/// header cannot trigger an oversized allocation.
pub fn decode_frame(src: &mut BytesMut) -> Result<Option<Envelope>, FrameError> {
    if src.len() < FRAME_HEADER_LEN {
        return Ok(None);
    }

    let payload_len = u32::from_be_bytes([src[0], src[1], src[2], src[3]]) as usize;
    if payload_len == 0 {
        return Err(FrameError::EmptyFrame);
    }
    if payload_len > MAX_FRAME_SIZE {
        return Err(FrameError::FrameTooLarge {
            actual: payload_len,
        });
    }

    let total_len = FRAME_HEADER_LEN
        .checked_add(payload_len)
        .ok_or(FrameError::FrameTooLarge {
            actual: payload_len,
        })?;

    if src.len() < total_len {
        src.reserve(total_len - src.len());
        return Ok(None);
    }

    src.advance(FRAME_HEADER_LEN);
    let payload = src.split_to(payload_len);
    let envelope: Envelope = serde_json::from_slice(&payload)?;

    if !is_version_compatible(envelope.version) {
        return Err(FrameError::IncompatibleVersion {
            remote: envelope.version,
        });
    }

    Ok(Some(envelope))
}

#[cfg(test)]
mod tests {
    use crate::PacketPayload;

    use super::*;

    #[test]
    fn frame_roundtrip_and_partial_reads() {
        let env = Envelope::new(
            42,
            PacketPayload::Ping {
                nonce: 99,
                message: Some("hello linux".to_owned()),
            },
        );
        let encoded = encode_frame(&env);
        assert!(encoded.is_ok());

        if let Ok(frame) = encoded {
            let mut incoming = BytesMut::new();
            incoming.extend_from_slice(&frame[..2]);
            assert!(matches!(decode_frame(&mut incoming), Ok(None)));

            incoming.extend_from_slice(&frame[2..10]);
            assert!(matches!(decode_frame(&mut incoming), Ok(None)));

            incoming.extend_from_slice(&frame[10..]);
            let decoded = decode_frame(&mut incoming);
            assert!(decoded.is_ok());
            assert_eq!(decoded.ok().flatten(), Some(env));
            assert!(incoming.is_empty());
        }
    }

    #[test]
    fn rejects_empty_and_oversized_frames() {
        let mut zero = BytesMut::from(&0u32.to_be_bytes()[..]);
        assert!(matches!(
            decode_frame(&mut zero),
            Err(FrameError::EmptyFrame)
        ));

        let too_big = u32::try_from(MAX_FRAME_SIZE + 1).unwrap_or(u32::MAX);
        let mut huge = BytesMut::from(&too_big.to_be_bytes()[..]);
        assert!(matches!(
            decode_frame(&mut huge),
            Err(FrameError::FrameTooLarge { .. })
        ));
    }

    #[test]
    fn rejects_incompatible_protocol_version() {
        let mut env = Envelope::new(1, PacketPayload::Heartbeat { seq: 1 });
        env.version = PROTOCOL_VERSION + 99;
        if let Ok(frame) = encode_frame(&env) {
            let mut buf = BytesMut::from(&frame[..]);
            assert!(matches!(
                decode_frame(&mut buf),
                Err(FrameError::IncompatibleVersion { .. })
            ));
        }
    }
}
