//! JSON-lines framing: one JSON document per line, bounded in size.

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest message accepted or produced, in bytes.
///
/// Video frames are carried as JSON with base64 data over the local agent and
/// control pipes.  The limit therefore needs headroom above the wire frame
/// limit (base64 expands the payload by roughly one third).
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Framing errors.
#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    /// The peer closed the pipe between two messages.
    #[error("the connection was closed")]
    Closed,
    /// The peer closed the pipe in the middle of a message.
    #[error("the connection was closed in the middle of a message")]
    Truncated,
    #[error("message of more than {MAX_MESSAGE_BYTES} bytes")]
    TooLarge,
    #[error("malformed message: {0}")]
    Malformed(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Reads newline-delimited JSON messages.
///
/// [`MessageReader::read`] is cancellation safe: bytes received so far stay
/// in the internal buffer when the future is dropped.
pub struct MessageReader<R> {
    inner: R,
    buffer: Vec<u8>,
    /// Number of buffered bytes already searched for a newline.
    scanned: usize,
}

impl<R: AsyncRead + Unpin> MessageReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            buffer: Vec::new(),
            scanned: 0,
        }
    }

    /// Reads the next message.
    pub async fn read<T: DeserializeOwned>(&mut self) -> Result<T, CodecError> {
        loop {
            if let Some(offset) = self.buffer[self.scanned..].iter().position(|b| *b == b'\n') {
                let end = self.scanned + offset;
                if end > MAX_MESSAGE_BYTES {
                    return Err(CodecError::TooLarge);
                }
                self.scanned = 0;
                let line = &self.buffer[..end];
                if line.iter().all(u8::is_ascii_whitespace) {
                    self.buffer.drain(..=end);
                    continue;
                }
                // Deserialize before removing the consumed bytes. Copying a
                // multi-megabyte JSON line first doubled local video traffic.
                let message =
                    serde_json::from_slice(line).map_err(|e| CodecError::Malformed(e.to_string()));
                self.buffer.drain(..=end);
                return message;
            }
            self.scanned = self.buffer.len();
            if self.buffer.len() > MAX_MESSAGE_BYTES {
                return Err(CodecError::TooLarge);
            }
            let mut chunk = [0u8; 8192];
            let read = self.inner.read(&mut chunk).await?;
            if read == 0 {
                return Err(if self.buffer.is_empty() {
                    CodecError::Closed
                } else {
                    CodecError::Truncated
                });
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }
}

/// Writes newline-delimited JSON messages.
pub struct MessageWriter<W> {
    inner: W,
    buffer: Vec<u8>,
}

impl<W: AsyncWrite + Unpin> MessageWriter<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            buffer: Vec::new(),
        }
    }

    /// Writes one message and flushes it.
    pub async fn write<T: Serialize>(&mut self, message: &T) -> Result<(), CodecError> {
        // serde_json never emits a raw newline: inside strings it is escaped.
        self.buffer.clear();
        serde_json::to_writer(&mut self.buffer, message)
            .map_err(|e| CodecError::Malformed(e.to_string()))?;
        if self.buffer.len() > MAX_MESSAGE_BYTES {
            return Err(CodecError::TooLarge);
        }
        self.buffer.push(b'\n');
        self.inner.write_all(&self.buffer).await?;
        self.inner.flush().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Sample {
        id: u32,
        text: String,
    }

    #[tokio::test]
    async fn round_trip_including_newlines_inside_strings() {
        let (a, b) = tokio::io::duplex(64);
        let mut writer = MessageWriter::new(a);
        let mut reader = MessageReader::new(b);
        let messages = [
            Sample {
                id: 1,
                text: "plain".into(),
            },
            Sample {
                id: 2,
                text: "two\nlines\r\n".into(),
            },
            Sample {
                id: 3,
                text: "x".repeat(10_000),
            },
        ];
        let send = async {
            for message in &messages {
                writer.write(message).await.unwrap();
            }
        };
        let receive = async {
            let mut got = Vec::new();
            for _ in 0..messages.len() {
                got.push(reader.read::<Sample>().await.unwrap());
            }
            got
        };
        let ((), got) = tokio::join!(send, receive);
        assert_eq!(got, messages);
    }

    #[tokio::test]
    async fn several_messages_in_one_chunk_and_blank_lines() {
        let (mut a, b) = tokio::io::duplex(1024);
        a.write_all(b"{\"id\":1,\"text\":\"a\"}\n\n  \n{\"id\":2,\"text\":\"b\"}\n")
            .await
            .unwrap();
        drop(a);
        let mut reader = MessageReader::new(b);
        assert_eq!(reader.read::<Sample>().await.unwrap().id, 1);
        assert_eq!(reader.read::<Sample>().await.unwrap().id, 2);
        assert!(matches!(
            reader.read::<Sample>().await,
            Err(CodecError::Closed)
        ));
    }

    #[tokio::test]
    async fn malformed_truncated_and_oversized_input() {
        let (mut a, b) = tokio::io::duplex(1024);
        a.write_all(b"not json\n{\"id\":").await.unwrap();
        drop(a);
        let mut reader = MessageReader::new(b);
        assert!(matches!(
            reader.read::<Sample>().await,
            Err(CodecError::Malformed(_))
        ));
        assert!(matches!(
            reader.read::<Sample>().await,
            Err(CodecError::Truncated)
        ));

        // A line that never ends is cut off instead of filling memory.
        let (mut a, b) = tokio::io::duplex(64 * 1024);
        let writer = tokio::spawn(async move {
            let chunk = vec![b'x'; 256 * 1024];
            for _ in 0..70 {
                if a.write_all(&chunk).await.is_err() {
                    break;
                }
            }
        });
        let mut reader = MessageReader::new(b);
        assert!(matches!(
            reader.read::<Sample>().await,
            Err(CodecError::TooLarge)
        ));
        drop(reader);
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn reading_is_cancellation_safe() {
        let (mut a, b) = tokio::io::duplex(1024);
        let mut reader = MessageReader::new(b);
        a.write_all(b"{\"id\":7,").await.unwrap();
        // The first attempt is abandoned half way through the message.
        let abandoned = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            reader.read::<Sample>(),
        )
        .await;
        assert!(abandoned.is_err());
        a.write_all(b"\"text\":\"ok\"}\n").await.unwrap();
        assert_eq!(
            reader.read::<Sample>().await.unwrap(),
            Sample {
                id: 7,
                text: "ok".into()
            }
        );
    }

    #[tokio::test]
    async fn oversized_messages_are_not_written() {
        let (a, _b) = tokio::io::duplex(64);
        let mut writer = MessageWriter::new(a);
        let huge = Sample {
            id: 1,
            text: "x".repeat(MAX_MESSAGE_BYTES),
        };
        assert!(matches!(
            writer.write(&huge).await,
            Err(CodecError::TooLarge)
        ));
    }
}
