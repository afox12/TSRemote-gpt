//! Length-checked TSRP frames over a QUIC stream.

use std::time::Duration;

use quinn::{ReadError, ReadExactError, RecvStream, SendStream, WriteError};
use tsremote_core::SessionId;
use tsremote_protocol::frame::{check_header, decode_payload};
use tsremote_protocol::{
    Extension, Frame, FrameHeader, HEADER_LEN, Message, ProtocolError, Version, encode_frame_with,
};

use crate::error::{NetworkError, Result};

fn read_error(error: ReadError) -> NetworkError {
    match error {
        ReadError::ConnectionLost(e) => e.into(),
        ReadError::Reset(code) => NetworkError::Lost(format!("stream reset by peer ({code})")),
        other => NetworkError::Lost(other.to_string()),
    }
}

fn write_error(error: WriteError) -> NetworkError {
    match error {
        WriteError::ConnectionLost(e) => e.into(),
        WriteError::Stopped(code) => NetworkError::Lost(format!("stream stopped by peer ({code})")),
        other => NetworkError::Lost(other.to_string()),
    }
}

/// Sending half of a framed stream.
pub struct FrameWriter {
    stream: SendStream,
}

impl FrameWriter {
    pub(crate) fn new(stream: SendStream) -> Self {
        Self { stream }
    }

    /// Sends one message as a frame of the current protocol version.
    pub async fn send(&mut self, session_id: SessionId, message: &Message) -> Result<()> {
        self.send_with(Version::CURRENT, session_id, message, &[])
            .await
    }

    /// Sends one message with an explicit version and extensions.
    pub async fn send_with(
        &mut self,
        version: Version,
        session_id: SessionId,
        message: &Message,
        extensions: &[Extension],
    ) -> Result<()> {
        let bytes = encode_frame_with(version, session_id, message, extensions)?;
        self.stream.write_all(&bytes).await.map_err(write_error)
    }

    /// Writes bytes without framing. Exists so that tests can send malformed
    /// input; product code always goes through [`FrameWriter::send`].
    pub async fn write_raw(&mut self, bytes: &[u8]) -> Result<()> {
        self.stream.write_all(bytes).await.map_err(write_error)
    }

    /// Lower-priority bulk streams yield to keyboard/control traffic.
    pub fn set_priority(&self, priority: i32) {
        let _ = self.stream.set_priority(priority);
    }

    /// Finishes the stream and waits (up to `flush_timeout`) until the peer
    /// has received everything written so far.
    pub async fn finish(&mut self, flush_timeout: Duration) {
        if self.stream.finish().is_ok() {
            let _ = tokio::time::timeout(flush_timeout, self.stream.stopped()).await;
        }
    }
}

/// Receiving half of a framed stream.
pub struct FrameReader {
    stream: RecvStream,
}

impl FrameReader {
    pub(crate) fn new(stream: RecvStream) -> Self {
        Self { stream }
    }

    /// Receives the next frame.
    ///
    /// The announced payload length is validated against the limit of the
    /// message type *before* any memory is allocated for the payload, so a
    /// peer cannot make this side reserve more than a few kilobytes for a
    /// handshake message or 64 KiB for any V0.1 message.
    ///
    /// Returns [`NetworkError::StreamFinished`] when the peer finished the
    /// stream cleanly between two frames.
    ///
    /// This future is **not cancellation safe**: dropping it in the middle of
    /// a frame loses the bytes read so far. Drive it from a dedicated task.
    pub async fn recv(&mut self) -> Result<Frame> {
        let mut head = [0u8; HEADER_LEN];
        match self.stream.read_exact(&mut head).await {
            Ok(()) => {}
            Err(ReadExactError::FinishedEarly(0)) => return Err(NetworkError::StreamFinished),
            Err(ReadExactError::FinishedEarly(got)) => {
                return Err(ProtocolError::Truncated {
                    needed: HEADER_LEN,
                    available: got,
                }
                .into());
            }
            Err(ReadExactError::ReadError(e)) => return Err(read_error(e)),
        }
        let header = FrameHeader::decode(&head)?;
        check_header(&header)?;

        let mut payload = vec![0u8; header.payload_len as usize];
        match self.stream.read_exact(&mut payload).await {
            Ok(()) => {}
            Err(ReadExactError::FinishedEarly(got)) => {
                return Err(ProtocolError::Truncated {
                    needed: payload.len(),
                    available: got,
                }
                .into());
            }
            Err(ReadExactError::ReadError(e)) => return Err(read_error(e)),
        }
        Ok(decode_payload(&header, &payload)?)
    }

    /// Tells the peer that nothing more will be read from this stream.
    pub fn stop(&mut self, code: u32) {
        let _ = self.stream.stop(quinn::VarInt::from_u32(code));
    }
}
