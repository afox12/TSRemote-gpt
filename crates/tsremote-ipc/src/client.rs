//! Client of the control pipe, used by the GUI and the CLI.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::io::{ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::NamedPipeClient;
use tokio::sync::{Mutex, MutexGuard, mpsc, oneshot};
use tsremote_platform::pipe::{self, ConnectError};

use crate::codec::{CodecError, MessageReader, MessageWriter};
use crate::control::{ClientMessage, Event, IpcError, Request, Response, ServerMessage};
use crate::media::{VideoReceiver, VideoSender, video_channel};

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

// These locks only protect short map operations and are never held over an
// await. A synchronous lock also lets cancellation remove a waiter in Drop.
type Pending = Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<Response, IpcError>>>>>;
type PipeWriter = MessageWriter<WriteHalf<NamedPipeClient>>;

struct PendingRequest {
    pending: Pending,
    id: u64,
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.id);
    }
}

/// A cancelled write may have sent only part of a JSON line. That pipe must
/// never be reused, even when the cancellation came from the caller rather
/// than our own deadline.
struct WriteInProgress<'a> {
    writer: MutexGuard<'a, Option<PipeWriter>>,
    client: &'a ControlClient,
    finished: bool,
}

impl Drop for WriteInProgress<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.writer.take();
            self.client.disconnect();
        }
    }
}

/// A connection to the service's control pipe.
///
/// Requests can be issued concurrently; replies are matched by id.
pub struct ControlClient {
    writer: Mutex<Option<PipeWriter>>,
    pending: Pending,
    closed: Arc<AtomicBool>,
    next_id: AtomicU64,
    events: Mutex<Option<mpsc::UnboundedReceiver<Event>>>,
    video: Mutex<Option<VideoReceiver>>,
    clipboard: Mutex<Option<mpsc::UnboundedReceiver<(u64, String)>>>,
    audio: Mutex<Option<mpsc::UnboundedReceiver<SoundFrame>>>,
    reader_task: tokio::task::JoinHandle<()>,
}

fn validate_background(ipc_version: u32, app_version: &str) -> Result<(), ClientError> {
    let incompatible =
        |message| ClientError::Service(IpcError::new("incompatible_version", message));
    if ipc_version != crate::IPC_VERSION {
        return Err(incompatible(format!(
            "后台 IPC 版本 {ipc_version} 与当前程序要求的 {} 不兼容，请更新程序和后台。",
            crate::IPC_VERSION,
        )));
    }
    let minimum = tsremote_core::version::MIN_BACKGROUND_VERSION;
    match tsremote_core::version::background_compatible(app_version, minimum) {
        Ok(true) => Ok(()),
        Ok(false) => Err(incompatible(format!(
            "后台 v{app_version} 低于当前程序要求的 v{minimum}，请更新后台。",
        ))),
        Err(error) => Err(incompatible(format!(
            "无法确认后台版本，未建立事件订阅：{error}",
        ))),
    }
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
        let pending: Pending = Arc::new(StdMutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (video_tx, video_rx) = video_channel();
        let (clipboard_tx, clipboard_rx) = mpsc::unbounded_channel();
        let (audio_tx, audio_rx) = mpsc::unbounded_channel();
        let reader_task = tokio::spawn(read_loop(
            MessageReader::new(read),
            pending.clone(),
            closed.clone(),
            event_tx,
            video_tx,
            clipboard_tx,
            audio_tx,
        ));
        Ok(Self {
            writer: Mutex::new(Some(MessageWriter::new(write))),
            pending,
            closed,
            next_id: AtomicU64::new(1),
            events: Mutex::new(Some(event_rx)),
            video: Mutex::new(Some(video_rx)),
            clipboard: Mutex::new(Some(clipboard_rx)),
            audio: Mutex::new(Some(audio_rx)),
            reader_task,
        })
    }

    /// Sends a request and waits for its reply. The deadline includes waiting
    /// for the writer and sending the message, not only waiting for a reply.
    pub async fn call(&self, request: Request, timeout: Duration) -> Result<Response, ClientError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(ClientError::Disconnected);
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id, tx);
        let _pending = PendingRequest {
            pending: self.pending.clone(),
            id,
        };
        let request = async {
            self.send(&ClientMessage { id, request }).await?;
            rx.await
                .map_err(|_| ClientError::Disconnected)?
                .map_err(ClientError::Service)
        };
        match tokio::time::timeout_at(deadline, request).await {
            Ok(result) => result,
            Err(_) => Err(ClientError::Timeout(timeout)),
        }
    }

    async fn send(&self, message: &ClientMessage) -> Result<(), ClientError> {
        let writer = self.writer.lock().await;
        if self.closed.load(Ordering::Acquire) || writer.is_none() {
            return Err(ClientError::Disconnected);
        }
        let mut write = WriteInProgress {
            writer,
            client: self,
            finished: false,
        };
        let result = write
            .writer
            .as_mut()
            .expect("checked above")
            .write(message)
            .await;
        match result {
            Ok(()) => {
                write.finished = true;
                Ok(())
            }
            Err(CodecError::TooLarge) => {
                // Serialization rejected it before touching the pipe.
                write.finished = true;
                Err(ClientError::Service(IpcError::invalid(
                    "the request is too large",
                )))
            }
            Err(_) => Err(ClientError::Disconnected),
        }
    }

    fn disconnect(&self) {
        self.closed.store(true, Ordering::Release);
        self.reader_task.abort();
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    /// Subscribes to service events. Can be called once per connection.
    ///
    /// The returned receiver ends when this client is dropped, so keep the
    /// client alive for as long as events are wanted.
    pub async fn subscribe(
        &self,
        timeout: Duration,
    ) -> Result<mpsc::UnboundedReceiver<Event>, ClientError> {
        // GetStatus deliberately remains available without compatibility checks:
        // startup uses it to discover and update a previous background. Probe
        // before sending a new request an older service cannot deserialize.
        match self.call(Request::GetStatus, timeout).await? {
            Response::Status(status) => {
                validate_background(status.ipc_version, &status.app_version)?;
            }
            other => return Err(ClientError::Unexpected(format!("{other:?}"))),
        }
        let receiver = self.events.lock().await.take().ok_or_else(|| {
            ClientError::Unexpected("events were already subscribed on this connection".into())
        })?;
        match self
            .call(
                Request::SubscribeVersioned {
                    ipc_version: crate::IPC_VERSION,
                },
                timeout,
            )
            .await?
        {
            Response::Ok => Ok(receiver),
            other => Err(ClientError::Unexpected(format!("{other:?}"))),
        }
    }
}

impl ControlClient {
    /// The pictures the service sends on this connection after
    /// [`Request::StartVideo`], with the session they belong to. Can be
    /// taken once.
    pub async fn take_video(&self) -> Option<VideoReceiver> {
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
        self.disconnect();
    }
}

async fn read_loop(
    mut reader: MessageReader<ReadHalf<NamedPipeClient>>,
    pending: Pending,
    closed: Arc<AtomicBool>,
    events: mpsc::UnboundedSender<Event>,
    video: VideoSender,
    clipboard: mpsc::UnboundedSender<(u64, String)>,
    audio: mpsc::UnboundedSender<SoundFrame>,
) {
    loop {
        match reader.read::<ServerMessage>().await {
            Ok(ServerMessage::Reply { id, ok, error }) => {
                if let Some(waiter) = pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id)
                {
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
                video.send(local_id, frame);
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
    closed.store(true, Ordering::Release);
    pending.lock().unwrap_or_else(|p| p.into_inner()).clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::windows::named_pipe::NamedPipeServer;
    use tsremote_platform::pipe::{PipeAccess, PipeListener};
    use tsremote_platform::security::current_user_sid;

    #[test]
    fn incompatible_backgrounds_cannot_start_event_subscriptions() {
        let minimum = tsremote_core::version::MIN_BACKGROUND_VERSION;
        assert!(validate_background(crate::IPC_VERSION, minimum).is_ok());
        assert!(validate_background(crate::IPC_VERSION, "99.0.0").is_ok());
        for (ipc_version, app_version) in [
            (1, minimum),
            (crate::IPC_VERSION + 1, minimum),
            (crate::IPC_VERSION, "0.2.9"),
            (crate::IPC_VERSION, "unknown"),
        ] {
            let error = validate_background(ipc_version, app_version).unwrap_err();
            assert_eq!(error.service_kind(), Some("incompatible_version"));
        }
    }

    async fn connected_pair() -> (ControlClient, NamedPipeServer) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            r"\\.\pipe\tsremote-client-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        );
        let access = PipeAccess::User(current_user_sid().unwrap());
        let mut listener = PipeListener::new(&name, &access, 1).unwrap();
        let server = listener.create().unwrap();
        let (client, connected) = tokio::join!(
            ControlClient::connect(&name, Duration::from_secs(2)),
            server.connect(),
        );
        connected.unwrap();
        (client.unwrap(), server)
    }

    fn large_request() -> Request {
        // Larger than the real pipe's 64 KiB input buffer, but a legal IPC
        // line. A server that does not read it makes write_all wait.
        Request::SendText {
            local_id: 1,
            text: "x".repeat(1024 * 1024),
        }
    }

    fn no_pending(client: &ControlClient) {
        assert!(client.pending.lock().unwrap().is_empty(), "a waiter leaked");
    }

    #[tokio::test]
    async fn a_stalled_video_consumer_never_blocks_control_replies() {
        let (client, server) = connected_pair().await;
        let mut video = client.take_video().await.unwrap();
        let (read, write) = tokio::io::split(server);
        let mut reader = MessageReader::new(read);
        let mut writer = MessageWriter::new(write);
        let serve = async {
            let request = reader.read::<ClientMessage>().await.unwrap();
            for timestamp_us in 0..100 {
                writer
                    .write(&ServerMessage::Video {
                        local_id: 7,
                        frame: crate::VideoFrameMsg {
                            width: 128,
                            height: 96,
                            timestamp_us,
                            keyframe: timestamp_us == 0,
                            data: vec![1; 1024],
                        },
                    })
                    .await
                    .unwrap();
            }
            writer
                .write(&ServerMessage::reply(request.id, Ok(Response::Ok)))
                .await
                .unwrap();
        };
        let (reply, ()) = tokio::join!(
            client.call(Request::GetStatus, Duration::from_secs(2)),
            serve
        );
        assert!(matches!(reply, Ok(Response::Ok)));
        assert!(matches!(
            video.recv().await,
            Some(crate::media::VideoDelivery::Recover(7))
        ));
    }

    #[tokio::test]
    async fn a_request_deadline_includes_waiting_for_the_writer() {
        let (client, server) = connected_pair().await;
        let held = client.writer.lock().await;
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            client.call(Request::GetStatus, Duration::from_millis(50)),
        )
        .await
        .expect("waiting for the writer ignored the request deadline");
        assert!(matches!(result, Err(ClientError::Timeout(_))));
        no_pending(&client);
        assert!(!client.closed.load(Ordering::Acquire));
        drop(held);

        // Nothing was written by the expired request, and the connection
        // remains usable by the next one.
        let (read, write) = tokio::io::split(server);
        let mut reader = MessageReader::new(read);
        let mut writer = MessageWriter::new(write);
        let serve = async {
            let request =
                tokio::time::timeout(Duration::from_secs(2), reader.read::<ClientMessage>())
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(request.request, Request::GetStatus);
            writer
                .write(&ServerMessage::reply(request.id, Ok(Response::Ok)))
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(
            client.call(Request::GetStatus, Duration::from_secs(2)),
            serve
        );
        assert!(matches!(result, Ok(Response::Ok)));
        no_pending(&client);
    }

    #[tokio::test]
    async fn a_timed_out_pipe_write_disconnects_only_if_it_was_partial() {
        let (client, server) = connected_pair().await;
        // Keep the real server connected but deliberately do not read. Windows
        // may buffer this whole message before the deadline on some machines.
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            client.call(large_request(), Duration::from_millis(100)),
        )
        .await
        .expect("a pipe write ignored the request deadline");
        assert!(matches!(result, Err(ClientError::Timeout(_))));
        no_pending(&client);
        if client.closed.load(Ordering::Acquire) {
            assert!(
                client.writer.lock().await.is_none(),
                "the partial line was retained"
            );
            assert!(matches!(
                client
                    .call(Request::GetStatus, Duration::from_secs(2))
                    .await,
                Err(ClientError::Disconnected),
            ));
        } else {
            // The OS accepted the complete write, so timing out while waiting
            // for its reply must leave the byte-stream connection reusable.
            assert!(client.writer.lock().await.is_some());
            let (read, write) = tokio::io::split(server);
            let mut reader = MessageReader::new(read);
            let mut writer = MessageWriter::new(write);
            let serve = async {
                let abandoned =
                    tokio::time::timeout(Duration::from_secs(2), reader.read::<ClientMessage>())
                        .await
                        .unwrap()
                        .unwrap();
                assert!(matches!(
                    abandoned.request,
                    Request::SendText { local_id: 1, text } if text.len() == 1024 * 1024
                ));
                let request =
                    tokio::time::timeout(Duration::from_secs(2), reader.read::<ClientMessage>())
                        .await
                        .unwrap()
                        .unwrap();
                assert_eq!(request.request, Request::GetStatus);
                writer
                    .write(&ServerMessage::reply(request.id, Ok(Response::Ok)))
                    .await
                    .unwrap();
            };
            let (result, ()) = tokio::join!(
                client.call(Request::GetStatus, Duration::from_secs(2)),
                serve
            );
            assert!(matches!(result, Ok(Response::Ok)));
            no_pending(&client);
        }
    }

    #[tokio::test]
    async fn cancelling_a_partial_write_closes_the_pipe_and_removes_its_waiter() {
        let (client, _server) = connected_pair().await;
        let client = Arc::new(client);
        let calling = client.clone();
        let task =
            tokio::spawn(
                async move { calling.call(large_request(), Duration::from_secs(30)).await },
            );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if client.writer.try_lock().is_err() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the write did not start"
            );
            tokio::task::yield_now().await;
        }
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(client.closed.load(Ordering::Acquire));
        assert!(client.writer.lock().await.is_none());
        no_pending(&client);
    }

    #[tokio::test]
    async fn cancelling_a_reply_wait_removes_only_that_request() {
        let (client, server) = connected_pair().await;
        let client = Arc::new(client);
        let (read, write) = tokio::io::split(server);
        let mut reader = MessageReader::new(read);
        let mut writer = MessageWriter::new(write);
        let calling = client.clone();
        let task = tokio::spawn(async move {
            calling
                .call(Request::GetStatus, Duration::from_secs(30))
                .await
        });
        let abandoned =
            tokio::time::timeout(Duration::from_secs(2), reader.read::<ClientMessage>())
                .await
                .unwrap()
                .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        no_pending(&client);
        assert!(!client.closed.load(Ordering::Acquire));
        // A late reply to the cancelled call is ignored; it cannot satisfy
        // the next call, whose id is different.
        writer
            .write(&ServerMessage::reply(abandoned.id, Ok(Response::Ok)))
            .await
            .unwrap();
        let serve = async {
            let request =
                tokio::time::timeout(Duration::from_secs(2), reader.read::<ClientMessage>())
                    .await
                    .unwrap()
                    .unwrap();
            assert_ne!(request.id, abandoned.id);
            writer
                .write(&ServerMessage::reply(request.id, Ok(Response::Ok)))
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(
            client.call(Request::GetStatus, Duration::from_secs(2)),
            serve
        );
        assert!(matches!(result, Ok(Response::Ok)));
        no_pending(&client);
    }
}
