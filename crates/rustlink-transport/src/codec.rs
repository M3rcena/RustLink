use bytes::BytesMut;
use rustlink_protocol::{Envelope, FrameError, decode_frame, encode_frame};
use tokio_util::codec::{Decoder, Encoder};

/// Error produced by [`EnvelopeCodec`].
#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    /// Underlying stream I/O error.
    #[error("stream I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Wire framing or JSON validation error.
    #[error("frame error: {0}")]
    Frame(#[from] FrameError),
}

/// Tokio framed codec wrapping RustLink's bounded length-prefixed wire format.
#[derive(Debug, Default, Clone, Copy)]
pub struct EnvelopeCodec;

impl Decoder for EnvelopeCodec {
    type Item = Envelope;
    type Error = CodecError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        Ok(decode_frame(src)?)
    }
}

impl Encoder<Envelope> for EnvelopeCodec {
    type Error = CodecError;

    fn encode(&mut self, item: Envelope, dst: &mut BytesMut) -> Result<(), Self::Error> {
        let bytes = encode_frame(&item)?;
        dst.extend_from_slice(&bytes);
        Ok(())
    }
}
