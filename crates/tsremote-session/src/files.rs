//! Sending files to the peer of a session.
//!
//! Every file travels on a QUIC stream of its own, opened by the sender:
//! `FileOffer`, then `FileChunk`s, then `FileEnd`. The receiver answers on
//! the same stream with one `FileResult`. Control messages and pictures are
//! therefore never held up by a file.

use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tsremote_core::{DeviceId, SessionId};
use tsremote_network::{FrameReader, FrameWriter, NetworkError};
use tsremote_protocol::message::{FileChunk, FileEnd, FileOffer, FileResult};
use tsremote_protocol::{Message, close_code};

use crate::error::{FailureKind, SessionError};

/// How long the sender waits for the receiver's verdict after the last byte.
const RESULT_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the receiving side waits for the application to accept or
/// refuse a file after its last byte arrived.
const VERDICT_TIMEOUT: Duration = Duration::from_secs(120);
/// Time allowed for the verdict to reach the sender.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);
/// Chunks that may wait for the application.
const QUEUED_CHUNKS: usize = 4;

/// A piece of a file that is being received.
#[derive(Debug)]
pub enum FileEvent {
    Data(Vec<u8>),
    /// Every announced byte arrived. Without this event the file is
    /// incomplete and must be discarded.
    End,
}

/// A file the peer of a session sends to this device. The peer is allowed
/// to (permission `file-transfer`); what happens with the bytes is up to
/// the application.
pub struct IncomingFile {
    pub local_id: u64,
    pub peer_device_id: DeviceId,
    pub peer_name: String,
    /// File name without any directory; already checked to be harmless.
    pub name: String,
    /// Exact number of bytes that will arrive.
    pub size: u64,
    /// The content. The channel closes without [`FileEvent::End`] when the
    /// transfer is cut short.
    pub events: mpsc::Receiver<FileEvent>,
    /// What to tell the sender: `Ok(text)` (for example where the file was
    /// saved) or `Err(reason)`. Dropping it refuses the file.
    pub verdict: oneshot::Sender<Result<String, String>>,
}

impl std::fmt::Debug for IncomingFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IncomingFile")
            .field("local_id", &self.local_id)
            .field("name", &self.name)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Sends one file. Created by `SessionManager::send_file`.
pub struct FileSender {
    writer: FrameWriter,
    reader: FrameReader,
    session_id: SessionId,
    remaining: u64,
}

impl FileSender {
    pub(crate) fn new(
        writer: FrameWriter,
        reader: FrameReader,
        session_id: SessionId,
        size: u64,
    ) -> Self {
        Self {
            writer,
            reader,
            session_id,
            remaining: size,
        }
    }

    /// Bytes that still have to be sent.
    pub fn remaining(&self) -> u64 {
        self.remaining
    }

    /// The reason the receiver gave for refusing, if it already answered.
    async fn refusal(&mut self) -> Option<String> {
        match tokio::time::timeout(Duration::from_secs(2), self.reader.recv()).await {
            Ok(Ok(frame)) => match frame.message {
                Message::FileResult(FileResult { ok: false, message }) => Some(message),
                _ => None,
            },
            _ => None,
        }
    }

    fn refused(reason: String) -> SessionError {
        SessionError::new(FailureKind::PermissionDenied, reason)
    }

    /// Sends the next piece of the file. Waits while the network is slower
    /// than the caller.
    pub async fn send(&mut self, data: Vec<u8>) -> Result<(), SessionError> {
        let len = data.len() as u64;
        if len > self.remaining {
            return Err(SessionError::new(
                FailureKind::InvalidRequest,
                "more data than the announced file size",
            ));
        }
        let chunk = Message::FileChunk(FileChunk { data });
        match self.writer.send(self.session_id, &chunk).await {
            Ok(()) => {
                self.remaining -= len;
                Ok(())
            }
            Err(NetworkError::Protocol(e)) => Err(SessionError::new(
                FailureKind::InvalidRequest,
                e.to_string(),
            )),
            // The receiver stopped reading: it usually said why.
            Err(e) => Err(match self.refusal().await {
                Some(reason) => Self::refused(reason),
                None => e.into(),
            }),
        }
    }

    /// Completes the transfer and returns what the receiver answered (for
    /// example where it saved the file).
    pub async fn finish(mut self) -> Result<String, SessionError> {
        if self.remaining != 0 {
            return Err(SessionError::new(
                FailureKind::InvalidRequest,
                "the file is shorter than announced",
            ));
        }
        let end = Message::FileEnd(FileEnd {});
        if let Err(e) = self.writer.send(self.session_id, &end).await {
            return Err(match self.refusal().await {
                Some(reason) => Self::refused(reason),
                None => e.into(),
            });
        }
        match tokio::time::timeout(RESULT_TIMEOUT, self.reader.recv()).await {
            Ok(Ok(frame)) => match frame.message {
                Message::FileResult(FileResult { ok: true, message }) => Ok(message),
                Message::FileResult(FileResult { ok: false, message }) => {
                    Err(Self::refused(message))
                }
                other => Err(SessionError::protocol(format!(
                    "{} instead of the result of the file transfer",
                    other.name()
                ))),
            },
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(SessionError::new(
                FailureKind::Timeout,
                "the remote device did not confirm the file",
            )),
        }
    }
}

/// Who sends the file that arrives on a stream.
pub(crate) struct FileSource {
    pub local_id: u64,
    pub session_id: SessionId,
    pub peer_device_id: DeviceId,
    pub peer_name: String,
}

/// Receives one file on a stream whose first frame was `offer`, hands it to
/// the application and answers the sender.
pub(crate) async fn receive_file(
    source: FileSource,
    offer: FileOffer,
    mut writer: FrameWriter,
    mut reader: FrameReader,
    files: &mpsc::Sender<IncomingFile>,
) {
    let session_id = source.session_id;
    let (events_tx, events_rx) = mpsc::channel(QUEUED_CHUNKS);
    let (verdict_tx, verdict_rx) = oneshot::channel();
    let size = offer.size;
    let incoming = IncomingFile {
        local_id: source.local_id,
        peer_device_id: source.peer_device_id,
        peer_name: source.peer_name,
        name: offer.name,
        size,
        events: events_rx,
        verdict: verdict_tx,
    };

    let outcome: Result<String, String> = if files.try_send(incoming).is_err() {
        Err("this device is busy with other files; try again in a moment".to_owned())
    } else {
        let mut received = 0u64;
        let complete = loop {
            let frame = match reader.recv().await {
                Ok(frame) if frame.header.session_id == session_id => frame,
                _ => break false,
            };
            match frame.message {
                Message::FileChunk(FileChunk { data }) => {
                    received += data.len() as u64;
                    // More than announced, or nobody wants the bytes any more.
                    if received > size || events_tx.send(FileEvent::Data(data)).await.is_err() {
                        break false;
                    }
                }
                Message::FileEnd(_) => {
                    break received == size && events_tx.send(FileEvent::End).await.is_ok();
                }
                _ => break false,
            }
        };
        // Closing the channel without `End` tells the application to discard
        // what it has.
        drop(events_tx);
        match tokio::time::timeout(VERDICT_TIMEOUT, verdict_rx).await {
            Ok(Ok(verdict)) => match verdict {
                Ok(text) if complete => Ok(text),
                Ok(_) => Err("the transfer was cut short".to_owned()),
                Err(reason) => Err(reason),
            },
            Ok(Err(_)) => Err("this device did not accept the file".to_owned()),
            Err(_) => Err("this device did not finish saving the file in time".to_owned()),
        }
    };

    let result = Message::FileResult(match outcome {
        Ok(message) => FileResult { ok: true, message },
        Err(message) => FileResult { ok: false, message },
    });
    let _ = writer.send(session_id, &result).await;
    writer.finish(FLUSH_TIMEOUT).await;
    // Whatever the sender still has on its way is not wanted.
    reader.stop(close_code::NORMAL);
}
