//! Client of the control pipe, used by the GUI and the CLI.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::NamedPipeClient;
use tokio::sync::{Mutex, mpsc, oneshot};
use tsremote_platform::pipe::{self, ConnectError};

use crate::codec::{CodecError, MessageReader, MessageWriter};
use crate::control::{ClientMessage, Event, IpcError, Request, Response, ServerMessage};
use crate::media::VideoFrameMsg;

/// Why a request could not be completed.
/// A frame of sound from the service: session, frame number, AAC frame.
pub type SoundFrame = (u64, u32, Vec<u8>);

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// No service is listening on the pipe.
    #[error(
        "the TS Remote service is not running (no process is listening on {0}); start it with \
         `tsremote service start`, or run `tsremote service console` for a per-user instance"
    )]
    ServiceNotRunning(String),
    /// Windows denied access to the pipe.
    #[error("access to the TS Remote service was denied: {0}")]
    AccessDenied(String),
    #[error("cannot connect to the TS Remote service: {0}")]
    Connect(String),
    /// The connection to the service was lost.
    #[error("the connection to the TS Remote service was lost")]
    Disconnected,
    #[error("the TS Remote service did not answer within {} s", .0.as_secs())]
    Timeout(Duration),
    /// The service answered with an error.
    #[error(transparent)]
    Service(#[from] IpcError),
    #[error("unexpected answer from the TS Remote service: {0}")]
    Unexpected(String),
}

impl ClientError {
    /// Category of a service-side failure (`not_paired`, ...), if it is one.
    pub fn service_kind(&self) -> Option<&str> {
        match self {
            ClientError::Service(e) => Some(&e.kind),
            _ => None,
        }
    }
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Response, IpcError>>>>>;

/// A connection to the service's control pipe.
///
/// Requests can be issued concurrently; replies are matched by id.
pub struct ControlClient {
    writer: Mutex<MessageWriter<WriteHalf<NamedPipeClient>>>,
    pending: Pending,
    next_id: AtomicU64,
    events: Mutex<Option<mpsc::UnboundedReceiver<Event>>>,
    video: Mutex<Option<mpsc::UnboundedReceiver<(u64, VideoFrameMsg)>>>,
    clipboard: Mutex<Option<mpsc::UnboundedReceiver<(u64, String)>>>,
    audio: Mutex<Option<mpsc::UnboundedReceiver<SoundFrame>>>,
    reader_task: tokio::task::JoinHandle<()>,
}

impl ControlClient {
    /// Connects to the control pipe `name`.
    pub async fn connect(name: &str, timeout: Duration) -> Result<Self, ClientError> {
        let pipe = pipe::connect(name, timeout).await.map_err(|e| match e {
            ConnectError::NotFound(name) => ClientError::ServiceNotRunning(name),
            e if e.is_access_denied() => ClientError::AccessDenied(e.to_string()),
            e => ClientError::Connect(e.to_string()),
        })?;
        let (read, write) = tokio::io::split(pipe);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (video_tx, video_rx) = mpsc::unbounded_channel();
        let (clipboard_tx, clipboard_rx) = mpsc::unbounded_channel();
        let (audio_tx, audio_rx) = mpsc::unbounded_channel();
        let reader_task = tokio::spawn(read_loop(
            MessageReader::new(read),
            pending.clone(),
            event_tx,
            video_tx,
            clipboard_tx,
            audio_tx,
        ));
        Ok(Self {
            writer: Mutex::new(MessageWriter::new(write)),
            pending,
            next_id: AtomicU64::new(1),
            events: Mutex::new(Some(event_rx)),
            video: Mutex::new(Some(video_rx)),
            clipboard: Mutex::new(Some(clipboard_rx)),
            audio: Mutex::new(Some(audio_rx)),
            reader_task,
        })
    }

    /// Sends a request and waits for its reply.
    pub async fn call(&self, request: Request, timeout: Duration) -> Result<Response, ClientError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let sent = self
            .writer
            .lock()
            .await
            .write(&ClientMessage { id, request })
            .await;
        if let Err(e) = sent {
            self.pending.lock().await.remove(&id);
            return Err(match e {
                CodecError::TooLarge => {
                    ClientError::Service(IpcError::invalid("the request is too large"))
                }
                _ => ClientError::Disconnected,
            });
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result.map_err(ClientError::Service),
            Ok(Err(_)) => Err(ClientError::Disconnected),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(ClientError::Timeout(timeout))
            }
        }
    }

    /// Subscribes to service events. Can be called once per connection.
    ///
    /// The returned receiver ends when this client is dropped, so keep the
    /// client alive for as long as events are wanted.
    pub async fn subscribe(
        &self,
        timeout: Duration,
    ) -> Result<mpsc::UnboundedReceiver<Event>, ClientError> {
        let receiver = self.events.lock().await.take().ok_or_else(|| {
            ClientError::Unexpected("events were already subscribed on this connection".into())
        })?;
        match self.call(Request::Subscribe, timeout).await? {
            Response::Ok => Ok(receiver),
            other => Err(ClientError::Unexpected(format!("{other:?}"))),
        }
    }
}

impl ControlClient {
    /// The pictures the service sends on this connection after
    /// [`Request::StartVideo`], with the session they belong to. Can be
    /// taken once.
    pub async fn take_video(&self) -> Option<mpsc::UnboundedReceiver<(u64, VideoFrameMsg)>> {
        self.video.lock().await.take()
    }
}

impl ControlClient {
    /// AAC frames of the sound of a device whose screen this connection
    /// views: session, frame number, frame. Can be taken once.
    pub async fn take_audio(&self) -> Option<mpsc::UnboundedReceiver<SoundFrame>> {
        self.audio.lock().await.take()
    }

    /// Text copied on a device whose screen this connection views, with
    /// the session it belongs to. Can be taken once.
    pub async fn take_clipboard(&self) -> Option<mpsc::UnboundedReceiver<(u64, String)>> {
        self.clipboard.lock().await.take()
    }
}

impl Drop for ControlClient {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

async fn read_loop(
    mut reader: MessageReader<ReadHalf<NamedPipeClient>>,
    pending: Pending,
    events: mpsc::UnboundedSender<Event>,
    video: mpsc::UnboundedSender<(u64, VideoFrameMsg)>,
    clipboard: mpsc::UnboundedSender<(u64, String)>,
    audio: mpsc::UnboundedSender<SoundFrame>,
) {
    loop {
        match reader.read::<ServerMessage>().await {
            Ok(ServerMessage::Reply { id, ok, error }) => {
                if let Some(waiter) = pending.lock().await.remove(&id) {
                    let result = match (ok, error) {
                        (Some(response), None) => Ok(response),
                        (_, Some(error)) => Err(error),
                        (None, None) => Err(IpcError::new("internal", "empty reply")),
                    };
                    let _ = waiter.send(result);
                }
            }
            Ok(ServerMessage::Event { event }) => {
                let _ = events.send(*event);
            }
            Ok(ServerMessage::Video { local_id, frame }) => {
                let _ = video.send((local_id, frame));
            }
            Ok(ServerMessage::Clipboard { local_id, text }) => {
                let _ = clipboard.send((local_id, text));
            }
            Ok(ServerMessage::Audio {
                local_id,
                sequence,
                data,
            }) => {
                let _ = audio.send((local_id, sequence, data));
            }
            Err(e) => {
                if !matches!(e, CodecError::Closed) {
                    tracing::debug!(error = %e, "control connection ended");
                }
                break;
            }
        }
    }
    // Wake everybody who still waits for a reply.
    pending.lock().await.clear();
}
