//! Per-session state shared between the manager and the session loop.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::sync::{broadcast, mpsc, oneshot};
use tsremote_core::SessionId;
use tsremote_network::PeerConnection;
use tsremote_protocol::message::VideoPacket;
use tsremote_protocol::types::CloseReason;
use tsremote_protocol::{Capabilities, Message};

use crate::error::SessionError;
use crate::event::{AudioFrame, Direction, SessionInfo};

/// Requests sent to the task that owns a session's connection.
pub(crate) enum Command {
    SendText {
        text: String,
        reply: oneshot::Sender<Result<u64, SessionError>>,
    },
    /// Sends a control message (video request, input events, ...).
    Send {
        message: Box<Message>,
        reply: oneshot::Sender<Result<(), SessionError>>,
    },
    /// A bounded, non-fatal diagnostic for this authenticated peer only.
    Notice {
        message: String,
        reply: oneshot::Sender<Result<(), SessionError>>,
    },
    Close {
        reason: CloseReason,
        message: String,
    },
}

/// Mutable state of a session. Guarded by one mutex so that related fields
/// (control channel, epoch, resume token) always change together.
pub(crate) struct EntryState {
    pub peer_capabilities: Capabilities,
    pub video_active: bool,
    pub info: SessionInfo,
    /// Sequence number of the next text message to send.
    pub next_text_seq: u64,
    /// Highest text sequence number received so far (duplicate filter).
    pub last_rx_text_seq: u64,
    /// Channel to the task currently serving the session, if any.
    pub control: Option<mpsc::Sender<Command>>,
    /// Secret required to resume the session (acceptor side).
    pub resume_token: [u8; 32],
    /// Incremented each time the session moves to a new connection. A task
    /// that still serves an older connection must not touch the session.
    pub epoch: u64,
    /// (Acceptor) when a disconnected session is given up.
    pub detached_until: Option<Instant>,
    /// Where the application puts pictures of this device's screen for the
    /// peer; present while a connection serves the session.
    pub video_out: Option<mpsc::Sender<VideoPacket>>,
    /// Pictures of the peer's screen, for whoever displays them.
    pub video_in: broadcast::Sender<Arc<VideoPacket>>,
    /// Where the application puts AAC frames of this device's sound for
    /// the peer; present while a connection serves the session.
    pub audio_out: Option<mpsc::Sender<Vec<u8>>>,
    pub microphone_out: Option<mpsc::Sender<Vec<u8>>>,
    /// The peer's sound, for whoever plays it.
    pub audio_in: broadcast::Sender<Arc<AudioFrame>>,
    /// The connection that serves the session at the moment, for opening
    /// further streams (files).
    pub link: Option<(PeerConnection, SessionId)>,
}

/// One session in the manager's table.
pub(crate) struct Entry {
    pub local_id: u64,
    pub direction: Direction,
    state: Mutex<EntryState>,
}

impl Entry {
    pub fn new(info: SessionInfo) -> Self {
        Self {
            local_id: info.local_id,
            direction: info.direction,
            state: Mutex::new(EntryState {
                peer_capabilities: Capabilities::NONE,
                video_active: false,
                info,
                next_text_seq: 1,
                last_rx_text_seq: 0,
                control: None,
                resume_token: [0; 32],
                epoch: 0,
                detached_until: None,
                video_out: None,
                video_in: broadcast::channel(12).0,
                audio_out: None,
                microphone_out: None,
                audio_in: broadcast::channel(64).0,
                link: None,
            }),
        }
    }

    /// Runs `f` with exclusive access to the state. Never call into the
    /// manager's table from inside `f` (lock order: table, then entry).
    pub fn with<T>(&self, f: impl FnOnce(&mut EntryState) -> T) -> T {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&mut guard)
    }

    pub fn snapshot(&self) -> SessionInfo {
        self.with(|state| state.info.clone())
    }
}
