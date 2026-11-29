//! The session manager: accepts and opens sessions, keeps them alive across
//! connection losses and cleans them up.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::{broadcast, mpsc, oneshot};
use tsremote_core::config::{NetworkConfig, SessionConfig};
use tsremote_core::timeutil::unix_now_secs;
use tsremote_core::{DeviceId, SessionId};
use tsremote_network::{Connector, IncomingConnection, PeerConnection};
use tsremote_protocol::input::InputEvent;
use tsremote_protocol::limits::{MAX_REASON_BYTES, MAX_TEXT_BYTES};
use tsremote_protocol::message::{
    AudioRequest, ClipboardData, FileOffer, InputEvents, ScreenInfo, VideoPacket, VideoRequest,
    VideoStop,
};
use tsremote_protocol::message::{
    ErrorMessage, ResumeRequest, SessionAccept, SessionCreate, SessionPurpose,
};
use tsremote_protocol::types::CloseReason;
use tsremote_protocol::{ErrorCode, Message, Permissions, close_code};
use tsremote_security::secret::constant_time_eq;
use tsremote_security::{DeviceIdentity, PairingCode, PairingManager, TrustStore, random};

use crate::backoff;
use crate::entry::{Command, Entry};
use crate::error::{FailureKind, SessionError};
use crate::event::{AudioFrame, Direction, RttStats, SessionEvent, SessionInfo, SessionState};
use crate::files::{FileSender, IncomingFile};
use crate::handshake::{
    Channel, ClientOutcome, ClientParams, ServerAuth, ServerParams, client_handshake,
    server_authenticate,
};
use crate::runner::{LoopContext, LoopExit, run_session};
use crate::verify::{NodeInfo, NodeVerifier};

/// Capacity of the event channel; slow subscribers skip older events.
const EVENT_CAPACITY: usize = 512;
/// Files from peers that may wait for the application at the same time.
const INCOMING_FILE_QUEUE: usize = 4;

/// How often expired, disconnected sessions are removed.
const REAP_INTERVAL: Duration = Duration::from_millis(250);

/// Settings of the session layer.
#[derive(Debug, Clone)]
pub struct SessionSettings {
    /// Name announced to peers.
    pub device_name: String,
    pub network: NetworkConfig,
    pub session: SessionConfig,
    /// Require peers to be verifiable Tailscale nodes and paired devices to
    /// keep using the node they were paired on.
    pub require_tailscale_identity: bool,
}

/// Finds the current addresses of a session's target before a reconnect
/// (Tailscale addresses can change, for example after re-authentication).
#[async_trait]
pub trait TargetResolver: Send + Sync + 'static {
    /// Returns `(remote address, local address to bind)`, or `None` to keep
    /// using the previous ones.
    async fn resolve(&self) -> Option<(SocketAddr, IpAddr)>;
}

/// A request to open a session to another device.
#[derive(Clone)]
pub struct ConnectRequest {
    /// Address of the remote TS Remote listener.
    pub remote: SocketAddr,
    /// Local address the connection is sent from.
    pub local_ip: IpAddr,
    /// Device expected at `remote`. `None` is only appropriate when pairing
    /// with a device whose identity is not known yet.
    pub expected_device: Option<DeviceId>,
    /// Pairing code shown on the remote device; set to pair, unset to
    /// authenticate as an already paired device.
    pub pairing_code: Option<PairingCode>,
    pub purpose: SessionPurpose,
    /// Tailscale node `remote` belongs to, when known.
    pub node: Option<NodeInfo>,
    /// Reconnect and resume after a connection loss.
    pub auto_reconnect: bool,
    /// Heartbeat interval override (probes use a short one).
    pub heartbeat_interval: Option<Duration>,
    pub resolver: Option<Arc<dyn TargetResolver>>,
}

impl ConnectRequest {
    /// An interactive session with automatic reconnect.
    pub fn new(remote: SocketAddr, local_ip: IpAddr) -> Self {
        Self {
            remote,
            local_ip,
            expected_device: None,
            pairing_code: None,
            purpose: SessionPurpose::INTERACTIVE,
            node: None,
            auto_reconnect: true,
            heartbeat_interval: None,
            resolver: None,
        }
    }
}

struct Inner {
    identity: Arc<DeviceIdentity>,
    trust: Arc<TrustStore>,
    pairing: Arc<PairingManager>,
    verifier: Arc<dyn NodeVerifier>,
    settings: SessionSettings,
    events: broadcast::Sender<SessionEvent>,
    /// Files sent by peers, until the application takes the receiving end.
    files_tx: mpsc::Sender<IncomingFile>,
    files_rx: Mutex<Option<mpsc::Receiver<IncomingFile>>>,
    table: Mutex<HashMap<u64, Arc<Entry>>>,
    next_local_id: AtomicU64,
    unauthenticated: AtomicU32,
    shutting_down: AtomicBool,
}

/// Decrements the count of unauthenticated connections when dropped.
struct UnauthenticatedSlot<'a>(&'a AtomicU32);

impl Drop for UnauthenticatedSlot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A session attached to a fresh connection on the accepting side.
struct Attached {
    entry: Arc<Entry>,
    epoch: u64,
    commands: mpsc::Receiver<Command>,
    session_id: SessionId,
    purpose: SessionPurpose,
}

/// Everything produced by a successful outgoing handshake.
struct Established {
    /// Keeps the UDP socket of the connection alive.
    _connector: Connector,
    connection: PeerConnection,
    channel: Channel,
    outcome: ClientOutcome,
}

fn purpose_name(purpose: SessionPurpose) -> String {
    purpose.name().to_owned()
}

fn exit_reason(exit: LoopExit) -> SessionError {
    match exit {
        LoopExit::Local(reason) => SessionError::from_local_close(reason),
        LoopExit::Peer(reason, message) => SessionError::from_peer_close(reason, &message),
        LoopExit::Failed(error) => error,
    }
}

fn not_connected() -> SessionError {
    SessionError::new(
        FailureKind::Network,
        "the session is not connected at the moment",
    )
}

impl Inner {
    fn table(&self) -> MutexGuard<'_, HashMap<u64, Arc<Entry>>> {
        self.table
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn entries(&self) -> Vec<Arc<Entry>> {
        self.table().values().cloned().collect()
    }

    fn publish(&self, entry: &Entry) {
        let _ = self.events.send(SessionEvent::Updated {
            session: Box::new(Self::info_of(entry)),
        });
    }

    /// Snapshot with a current "remaining" time for disconnected sessions.
    fn info_of(entry: &Entry) -> SessionInfo {
        entry.with(|state| {
            let mut info = state.info.clone();
            if let (SessionState::AwaitingPeer { remaining_ms }, Some(until)) =
                (&mut info.state, state.detached_until)
            {
                *remaining_ms = until.saturating_duration_since(Instant::now()).as_millis() as u64;
            }
            info
        })
    }

    fn new_info(&self, direction: Direction, purpose: SessionPurpose) -> SessionInfo {
        SessionInfo {
            local_id: self.next_local_id.fetch_add(1, Ordering::SeqCst),
            session_id: SessionId::ZERO,
            direction,
            purpose: purpose_name(purpose),
            peer_device_id: DeviceId::ZERO,
            peer_name: String::new(),
            peer_app_version: String::new(),
            remote_addr: None,
            state: SessionState::Connecting,
            created_at_unix: unix_now_secs(),
            connected_at_unix: None,
            resumed: false,
            reconnects: 0,
            rtt: RttStats::default(),
            quic_rtt_micros: 0,
            heartbeats_sent: 0,
            heartbeats_acked: 0,
            probes_sent: 0,
            probes_acked: 0,
            texts_sent: 0,
            texts_received: 0,
            permissions: Permissions::NONE,
            tailscale_node_id: None,
            tailscale_node_name: None,
        }
    }

    /// Marks the session closed, removes it and announces the final state.
    fn finalize(&self, entry: &Entry, reason: SessionError) {
        entry.with(|state| {
            state.control = None;
            state.detached_until = None;
            state.info.state = SessionState::Closed { reason };
        });
        self.table().remove(&entry.local_id);
        self.publish(entry);
    }

    // ----------------------------------------------------------------- //
    // Accepting side
    // ----------------------------------------------------------------- //

    async fn handle_incoming(self: Arc<Self>, incoming: IncomingConnection) {
        if self.shutting_down.load(Ordering::SeqCst) {
            incoming.refuse();
            return;
        }
        // Bound the number of peers that have not proven who they are.
        let pending = self.unauthenticated.fetch_add(1, Ordering::SeqCst);
        let slot = UnauthenticatedSlot(&self.unauthenticated);
        if pending >= self.settings.network.max_unauthenticated {
            tracing::warn!(remote = %incoming.remote_address(), "too many pending handshakes; refusing");
            incoming.refuse();
            return;
        }
        let remote = incoming.remote_address();
        let auth_timeout = self.settings.network.auth_timeout();

        let connection = match incoming.accept(auth_timeout).await {
            Ok(connection) => connection,
            Err(e) => {
                tracing::debug!(%remote, error = %e, "handshake failed");
                let _ = self.events.send(SessionEvent::Rejected {
                    remote,
                    device_id: None,
                    reason: e.into(),
                });
                return;
            }
        };
        let peer = connection.peer_device_id();

        let setup = tokio::time::timeout(auth_timeout, async {
            let (writer, reader) = connection.accept_control().await?;
            let mut channel = Channel { writer, reader };
            let auth = server_authenticate(
                &connection,
                &mut channel,
                ServerParams {
                    device_id: self.identity.device_id(),
                    device_name: &self.settings.device_name,
                    trust: &self.trust,
                    pairing: &self.pairing,
                    verifier: self.verifier.as_ref(),
                    require_node: self.settings.require_tailscale_identity,
                },
            )
            .await?;
            if auth.paired_now {
                tracing::info!(device = %peer, name = %auth.peer.name, "paired with a new device");
                let _ = self.events.send(SessionEvent::Paired {
                    device_id: peer,
                    name: auth.peer.name.clone(),
                    direction: Direction::Incoming,
                });
            }
            let attached = self
                .attach_incoming(&connection, &mut channel, &auth)
                .await?;
            Ok::<_, SessionError>((channel, attached))
        })
        .await;

        let (channel, attached) = match setup {
            Ok(Ok(result)) => result,
            Ok(Err(reason)) => {
                tracing::info!(%remote, device = %peer, kind = ?reason.kind, "connection rejected: {reason}");
                let _ = self.events.send(SessionEvent::Rejected {
                    remote,
                    device_id: Some(peer),
                    reason,
                });
                return;
            }
            Err(_) => {
                connection.close(close_code::TIMEOUT, "authentication timeout");
                let reason = SessionError::new(
                    FailureKind::Timeout,
                    "the connecting device did not authenticate in time",
                );
                tracing::info!(%remote, device = %peer, "connection rejected: {reason}");
                let _ = self.events.send(SessionEvent::Rejected {
                    remote,
                    device_id: Some(peer),
                    reason,
                });
                return;
            }
        };
        drop(slot);

        let Attached {
            entry,
            epoch,
            mut commands,
            session_id,
            purpose,
        } = attached;
        self.publish(&entry);
        let exit = run_session(LoopContext {
            connection: &connection,
            writer: channel.writer,
            reader: channel.reader,
            session_id,
            heartbeat_interval: self.settings.session.heartbeat_interval(),
            heartbeat_timeout: self.settings.session.heartbeat_timeout(),
            entry: &entry,
            events: &self.events,
            commands: &mut commands,
            files: &self.files_tx,
        })
        .await;
        self.finish_incoming(&entry, epoch, exit, purpose);
    }

    /// Handles `SessionCreate`: authorizes the device, then resumes an
    /// existing session or creates a new one, and confirms it to the peer.
    async fn attach_incoming(
        &self,
        connection: &PeerConnection,
        channel: &mut Channel,
        auth: &ServerAuth,
    ) -> Result<Attached, SessionError> {
        for _ in 0..2 {
            let create = match channel.recv_message().await? {
                Message::SessionCreate(create) => create,
                other => {
                    let text = format!("expected SessionCreate, received {}", other.name());
                    return Err(channel
                        .reject(connection, ErrorCode::UNEXPECTED_MESSAGE, &text)
                        .await);
                }
            };
            if self.settings.require_tailscale_identity {
                let current = self.verifier.verify(connection.remote_address().ip()).await;
                if !matches!(current, Ok(Some(ref node)) if auth.node.as_ref()
                    .is_some_and(|authenticated| authenticated.stable_id == node.stable_id))
                {
                    return Err(channel
                        .reject(
                            connection,
                            ErrorCode::TAILSCALE_IDENTITY,
                            "the Tailscale node is no longer authorized",
                        )
                        .await);
                }
            }
            // Authorization: being paired is not enough, the device needs the
            // right to open sessions here. Checked for resumed sessions too,
            // so a permission change takes effect on the next reconnect.
            if !auth.permissions.contains(Permissions::INCOMING_SESSION)
                || (self.settings.require_tailscale_identity
                    && auth
                        .node
                        .as_ref()
                        .is_none_or(|node| !self.trust.tailnet_allowed(&node.stable_id)))
            {
                return Err(channel
                    .reject(
                        connection,
                        ErrorCode::PERMISSION_DENIED,
                        "the device is paired but not allowed to open sessions on this device",
                    )
                    .await);
            }
            let SessionCreate { purpose, resume } = create;

            let (attached, resumed) = match resume {
                Some(request) => match self.try_resume(auth.peer.device_id, &request) {
                    Some(attached) => (attached, true),
                    None => {
                        let error = ErrorMessage::non_fatal(
                            ErrorCode::SESSION_NOT_FOUND,
                            "the session cannot be resumed",
                        );
                        channel
                            .send(SessionId::ZERO, &Message::Error(error))
                            .await?;
                        continue;
                    }
                },
                None => {
                    let incoming = self
                        .entries()
                        .iter()
                        .filter(|e| e.direction == Direction::Incoming)
                        .count();
                    if incoming >= self.settings.network.max_connections as usize {
                        return Err(channel
                            .reject(
                                connection,
                                ErrorCode::LIMIT_REACHED,
                                "the device cannot accept more sessions",
                            )
                            .await);
                    }
                    (self.create_incoming(purpose), false)
                }
            };

            let token = attached.entry.with(|state| {
                state.peer_capabilities = auth.peer.capabilities;
                let info = &mut state.info;
                info.peer_device_id = auth.peer.device_id;
                info.peer_name = auth.peer.name.clone();
                info.peer_app_version = auth.peer.app_version.clone();
                info.remote_addr = Some(connection.remote_address());
                info.state = SessionState::Active;
                info.connected_at_unix = Some(unix_now_secs());
                info.resumed = resumed;
                info.permissions = auth.permissions;
                info.tailscale_node_id = auth.node.as_ref().map(|n| n.stable_id.clone());
                info.tailscale_node_name = auth.node.as_ref().map(|n| n.name.clone());
                state.resume_token
            });
            let session = &self.settings.session;
            let accept = Message::SessionAccept(SessionAccept {
                resume_token: token,
                resumed,
                heartbeat_interval_ms: session.heartbeat_interval_ms.min(u32::MAX.into()) as u32,
                heartbeat_timeout_ms: session.heartbeat_timeout_ms.min(u32::MAX.into()) as u32,
                resume_ttl_ms: session.resume_ttl_ms.min(u32::MAX.into()) as u32,
                permissions: auth.permissions,
            });
            if let Err(e) = channel.send(attached.session_id, &accept).await {
                self.finish_incoming(
                    &attached.entry,
                    attached.epoch,
                    LoopExit::Failed(e.clone()),
                    attached.purpose,
                );
                return Err(e);
            }
            return Ok(attached);
        }
        Err(channel
            .reject(
                connection,
                ErrorCode::PROTOCOL_VIOLATION,
                "too many session requests",
            )
            .await)
    }

    fn create_incoming(&self, purpose: SessionPurpose) -> Attached {
        let mut info = self.new_info(Direction::Incoming, purpose);
        let session_id = random::session_id();
        info.session_id = session_id;
        let entry = Arc::new(Entry::new(info));
        let (control, commands) = mpsc::channel(16);
        let epoch = entry.with(|state| {
            state.control = Some(control);
            state.resume_token = random::bytes();
            state.epoch = 1;
            state.epoch
        });
        self.table().insert(entry.local_id, entry.clone());
        Attached {
            entry,
            epoch,
            commands,
            session_id,
            purpose,
        }
    }

    /// Moves an existing session of `peer` onto a new connection when the
    /// request names it and carries its current resume token.
    fn try_resume(&self, peer: DeviceId, request: &ResumeRequest) -> Option<Attached> {
        for entry in self.entries() {
            if entry.direction != Direction::Incoming {
                continue;
            }
            let attached = entry.with(|state| {
                let info = &state.info;
                if info.session_id != request.session_id
                    || info.peer_device_id != peer
                    || info.state.is_closed()
                    || !constant_time_eq(&state.resume_token, &request.token)
                {
                    return None;
                }
                // The peer moved on: retire the task serving the old connection.
                if let Some(old) = state.control.take() {
                    let _ = old.try_send(Command::Close {
                        reason: CloseReason::REPLACED,
                        message: String::new(),
                    });
                }
                let (control, commands) = mpsc::channel(16);
                state.control = Some(control);
                state.epoch += 1;
                // The token is single use: a captured one is useless afterwards.
                state.resume_token = random::bytes();
                state.detached_until = None;
                state.info.reconnects += 1;
                let purpose = if state.info.purpose == SessionPurpose::PROBE.name() {
                    SessionPurpose::PROBE
                } else {
                    SessionPurpose::INTERACTIVE
                };
                Some((state.epoch, commands, state.info.session_id, purpose))
            });
            if let Some((epoch, commands, session_id, purpose)) = attached {
                return Some(Attached {
                    entry,
                    epoch,
                    commands,
                    session_id,
                    purpose,
                });
            }
        }
        None
    }

    /// Decides what happens to an incoming session after its connection ended.
    fn finish_incoming(
        &self,
        entry: &Arc<Entry>,
        epoch: u64,
        exit: LoopExit,
        purpose: SessionPurpose,
    ) {
        let ttl = self.settings.session.resume_ttl();
        let reason = exit_reason(exit);
        let keep = reason.is_retryable()
            && reason.kind != FailureKind::ShuttingDown
            && !ttl.is_zero()
            && purpose == SessionPurpose::INTERACTIVE
            && !self.shutting_down.load(Ordering::SeqCst);

        enum Outcome {
            Stale,
            Detached,
            Closed,
        }
        let outcome = entry.with(|state| {
            // A newer connection already took the session over.
            if state.epoch != epoch {
                return Outcome::Stale;
            }
            state.control = None;
            state.info.connected_at_unix = None;
            if keep {
                state.detached_until = Some(Instant::now() + ttl);
                state.info.state = SessionState::AwaitingPeer {
                    remaining_ms: ttl.as_millis() as u64,
                };
                Outcome::Detached
            } else {
                Outcome::Closed
            }
        });
        match outcome {
            Outcome::Stale => {}
            Outcome::Detached => {
                tracing::info!(session = %entry.snapshot().session_id, "connection lost ({reason}); waiting for the peer to resume");
                self.publish(entry);
            }
            Outcome::Closed => {
                tracing::info!(session = %entry.snapshot().session_id, "session closed: {reason}");
                self.finalize(entry, reason);
            }
        }
    }

    /// Removes disconnected sessions whose resume window has passed.
    fn reap(&self) {
        let now = Instant::now();
        for entry in self.entries() {
            let expired = entry.with(|state| {
                state.control.is_none() && state.detached_until.is_some_and(|until| until <= now)
            });
            if expired {
                self.finalize(
                    &entry,
                    SessionError::new(
                        FailureKind::Timeout,
                        "the remote device did not reconnect in time",
                    ),
                );
            }
        }
    }

    // ----------------------------------------------------------------- //
    // Connecting side
    // ----------------------------------------------------------------- //

    async fn establish(
        &self,
        request: &ConnectRequest,
        resume: Option<ResumeRequest>,
    ) -> Result<Established, SessionError> {
        let connector = Connector::bind(request.local_ip, &self.settings.network)?;
        let connection = connector
            .connect(&self.identity, request.remote, request.expected_device)
            .await?;
        if self.settings.require_tailscale_identity {
            let actual = self
                .verifier
                .verify(connection.remote_address().ip())
                .await
                .map_err(|_| {
                    SessionError::new(
                        FailureKind::TailscaleIdentity,
                        "the target Tailscale identity could not be verified",
                    )
                })?;
            if actual.as_ref().is_none_or(|node| {
                request
                    .node
                    .as_ref()
                    .is_none_or(|expected| node.stable_id != expected.stable_id)
            }) {
                connection.close(close_code::UNAUTHORIZED, "tailscale identity");
                return Err(SessionError::new(
                    FailureKind::TailscaleIdentity,
                    "the remote address is not the expected current Tailscale node",
                ));
            }
        }
        let handshake = async {
            let (writer, reader) = connection.open_control().await?;
            let mut channel = Channel { writer, reader };
            let outcome = client_handshake(
                &connection,
                &mut channel,
                ClientParams {
                    device_id: self.identity.device_id(),
                    device_name: &self.settings.device_name,
                    trust: &self.trust,
                    pairing_code: request.pairing_code.as_ref(),
                    purpose: request.purpose,
                    resume,
                    node: request.node.as_ref(),
                    require_node: self.settings.require_tailscale_identity,
                },
            )
            .await?;
            Ok::<_, SessionError>((channel, outcome))
        };
        match tokio::time::timeout(self.settings.network.auth_timeout(), handshake).await {
            Ok(Ok((channel, outcome))) => Ok(Established {
                _connector: connector,
                connection,
                channel,
                outcome,
            }),
            Ok(Err(e)) => {
                connection.close(close_code::NORMAL, "handshake failed");
                Err(e)
            }
            Err(_) => {
                connection.close(close_code::TIMEOUT, "handshake timeout");
                Err(SessionError::new(
                    FailureKind::Timeout,
                    "the remote device did not complete the handshake in time",
                ))
            }
        }
    }

    /// Owns an outgoing session for its whole life, across reconnects.
    async fn run_outgoing(
        self: Arc<Self>,
        entry: Arc<Entry>,
        mut commands: mpsc::Receiver<Command>,
        mut request: ConnectRequest,
        first: oneshot::Sender<Result<SessionInfo, SessionError>>,
    ) {
        let mut first = Some(first);
        let mut resume: Option<ResumeRequest> = None;
        let mut attempt = 0u32;
        let session_config = self.settings.session.clone();

        loop {
            // ---- connect and authenticate, unless the user gives up first.
            let established = {
                let connect = self.establish(&request, resume.clone());
                tokio::pin!(connect);
                loop {
                    tokio::select! {
                        result = &mut connect => break Some(result),
                        command = commands.recv() => match command {
                            None | Some(Command::Close { .. }) => break None,
                            Some(Command::SendText { reply, .. }) => {
                                let _ = reply.send(Err(not_connected()));
                            }
                            Some(Command::Send { reply, .. } | Command::Notice { reply, .. }) => {
                                let _ = reply.send(Err(not_connected()));
                            }
                        },
                    }
                }
            };
            let failure = match established {
                None => {
                    let reason = SessionError::from_local_close(CloseReason::USER);
                    if let Some(first) = first.take() {
                        let _ = first.send(Err(reason.clone()));
                    }
                    self.finalize(&entry, reason);
                    return;
                }
                Some(Ok(established)) => {
                    let Established {
                        _connector,
                        connection,
                        channel,
                        outcome,
                    } = established;
                    let was_reconnect = first.is_none();
                    attempt = 0;
                    if outcome.paired_now {
                        tracing::info!(device = %outcome.server.device_id, name = %outcome.server.name, "paired with a new device");
                        let _ = self.events.send(SessionEvent::Paired {
                            device_id: outcome.server.device_id,
                            name: outcome.server.name.clone(),
                            direction: Direction::Outgoing,
                        });
                    }
                    // From now on only this exact device is acceptable, and
                    // the pairing code (single use) is no longer needed.
                    request.expected_device = Some(outcome.server.device_id);
                    request.pairing_code = None;
                    resume = Some(ResumeRequest {
                        session_id: outcome.session_id,
                        token: outcome.accept.resume_token,
                    });
                    entry.with(|state| {
                        state.peer_capabilities = outcome.server.capabilities;
                        let info = &mut state.info;
                        info.session_id = outcome.session_id;
                        info.peer_device_id = outcome.server.device_id;
                        info.peer_name = outcome.server.name.clone();
                        info.peer_app_version = outcome.server.app_version.clone();
                        info.remote_addr = Some(connection.remote_address());
                        info.state = SessionState::Active;
                        info.connected_at_unix = Some(unix_now_secs());
                        info.resumed = outcome.accept.resumed;
                        info.permissions = outcome.accept.permissions;
                        info.tailscale_node_id = request.node.as_ref().map(|n| n.stable_id.clone());
                        info.tailscale_node_name = request.node.as_ref().map(|n| n.name.clone());
                        if was_reconnect {
                            info.reconnects += 1;
                        }
                        if !outcome.accept.resumed {
                            // The remote side started a new session, so its
                            // text counter starts again from one.
                            state.last_rx_text_seq = 0;
                        }
                        state.epoch += 1;
                    });
                    if let Some(first) = first.take() {
                        let _ = first.send(Ok(Self::info_of(&entry)));
                    }
                    self.publish(&entry);

                    let interval = request
                        .heartbeat_interval
                        .unwrap_or(session_config.heartbeat_interval());
                    let exit = run_session(LoopContext {
                        connection: &connection,
                        writer: channel.writer,
                        reader: channel.reader,
                        session_id: outcome.session_id,
                        heartbeat_interval: interval,
                        heartbeat_timeout: session_config.heartbeat_timeout().max(interval * 3),
                        entry: &entry,
                        events: &self.events,
                        commands: &mut commands,
                        files: &self.files_tx,
                    })
                    .await;
                    exit_reason(exit)
                }
                Some(Err(error)) => {
                    // A first connection that fails is reported to the caller
                    // instead of being retried behind their back.
                    if let Some(first) = first.take() {
                        let _ = first.send(Err(error.clone()));
                        self.finalize(&entry, error);
                        return;
                    }
                    error
                }
            };

            // ---- decide whether to try again.
            let retry = failure.is_retryable()
                && request.auto_reconnect
                && request.purpose == SessionPurpose::INTERACTIVE
                && !self.shutting_down.load(Ordering::SeqCst);
            attempt += 1;
            let max = session_config.reconnect_max_attempts;
            if !retry || (max > 0 && attempt > max) {
                tracing::info!(local_id = entry.local_id, "session closed: {failure}");
                self.finalize(&entry, failure);
                return;
            }
            let jitter = random::below(1000) as f64 / 999.0;
            let delay = backoff::delay(
                attempt,
                session_config.reconnect_initial_delay(),
                session_config.reconnect_max_delay(),
                jitter,
            );
            tracing::info!(
                local_id = entry.local_id,
                attempt,
                delay_ms = delay.as_millis() as u64,
                "connection lost ({failure}); reconnecting"
            );
            entry.with(|state| {
                state.info.connected_at_unix = None;
                state.info.state = SessionState::Reconnecting {
                    attempt,
                    retry_in_ms: delay.as_millis() as u64,
                };
            });
            self.publish(&entry);

            let sleep = tokio::time::sleep(delay);
            tokio::pin!(sleep);
            let cancelled = loop {
                tokio::select! {
                    () = &mut sleep => break false,
                    command = commands.recv() => match command {
                        None | Some(Command::Close { .. }) => break true,
                        Some(Command::SendText { reply, .. }) => {
                            let _ = reply.send(Err(not_connected()));
                        }
                        Some(Command::Send { reply, .. } | Command::Notice { reply, .. }) => {
                            let _ = reply.send(Err(not_connected()));
                        }
                    },
                }
            };
            if cancelled {
                self.finalize(&entry, SessionError::from_local_close(CloseReason::USER));
                return;
            }
            if let Some(resolver) = &request.resolver
                && let Some((remote, local_ip)) = resolver.resolve().await
            {
                request.remote = remote;
                request.local_ip = local_ip;
            }
        }
    }
}

/// Entry point of the session layer. Cheap to clone.
#[derive(Clone)]
pub struct SessionManager {
    inner: Arc<Inner>,
}

impl SessionManager {
    /// Creates the manager. Must be called inside a Tokio runtime.
    pub fn new(
        identity: Arc<DeviceIdentity>,
        trust: Arc<TrustStore>,
        pairing: Arc<PairingManager>,
        verifier: Arc<dyn NodeVerifier>,
        settings: SessionSettings,
    ) -> Self {
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let (files_tx, files_rx) = mpsc::channel(INCOMING_FILE_QUEUE);
        let inner = Arc::new(Inner {
            identity,
            trust,
            pairing,
            verifier,
            settings,
            events,
            files_tx,
            files_rx: Mutex::new(Some(files_rx)),
            table: Mutex::new(HashMap::new()),
            next_local_id: AtomicU64::new(1),
            unauthenticated: AtomicU32::new(0),
            shutting_down: AtomicBool::new(false),
        });
        let weak: Weak<Inner> = Arc::downgrade(&inner);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(REAP_INTERVAL);
            loop {
                ticker.tick().await;
                match weak.upgrade() {
                    Some(inner) => inner.reap(),
                    None => break,
                }
            }
        });
        Self { inner }
    }

    /// Identity of this device.
    pub fn device_id(&self) -> DeviceId {
        self.inner.identity.device_id()
    }

    /// Subscribes to session events.
    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.inner.events.subscribe()
    }

    /// Handles a connection attempt in the background.
    pub fn accept(&self, incoming: IncomingConnection) {
        tokio::spawn(self.inner.clone().handle_incoming(incoming));
    }

    /// Opens a session. Resolves when the session is established or the
    /// first attempt has failed.
    pub async fn connect(&self, request: ConnectRequest) -> Result<SessionInfo, SessionError> {
        if self.inner.shutting_down.load(Ordering::SeqCst) {
            return Err(SessionError::new(
                FailureKind::ShuttingDown,
                "TS Remote is shutting down",
            ));
        }
        let mut info = self.inner.new_info(Direction::Outgoing, request.purpose);
        info.remote_addr = Some(request.remote);
        if let Some(expected) = request.expected_device {
            info.peer_device_id = expected;
        }
        let entry = Arc::new(Entry::new(info));
        let (control, commands) = mpsc::channel(16);
        entry.with(|state| state.control = Some(control));
        self.inner.table().insert(entry.local_id, entry.clone());
        self.inner.publish(&entry);

        let (first_tx, first_rx) = oneshot::channel();
        tokio::spawn(
            self.inner
                .clone()
                .run_outgoing(entry, commands, request, first_tx),
        );
        first_rx.await.unwrap_or_else(|_| {
            Err(SessionError::new(
                FailureKind::Internal,
                "the session task ended unexpectedly",
            ))
        })
    }

    /// All sessions that have not ended.
    pub fn sessions(&self) -> Vec<SessionInfo> {
        let mut sessions: Vec<_> = self
            .inner
            .entries()
            .iter()
            .map(|e| Inner::info_of(e))
            .collect();
        sessions.sort_by_key(|s| s.local_id);
        sessions
    }

    pub fn session(&self, local_id: u64) -> Option<SessionInfo> {
        self.inner.table().get(&local_id).map(|e| Inner::info_of(e))
    }

    /// Current screen ownership, used to reject delayed notifications after
    /// stop/disconnect. A queued event alone is not proof of an active view.
    pub fn is_video_active(&self, local_id: u64) -> bool {
        self.inner.table().get(&local_id).is_some_and(|entry| {
            entry.with(|state| state.video_active && state.info.state.is_active())
        })
    }

    fn entry(&self, local_id: u64) -> Result<Arc<Entry>, SessionError> {
        self.inner.table().get(&local_id).cloned().ok_or_else(|| {
            SessionError::new(
                FailureKind::InvalidRequest,
                format!("there is no session {local_id}"),
            )
        })
    }

    /// Sends a text message; returns its sequence number.
    pub async fn send_text(&self, local_id: u64, text: String) -> Result<u64, SessionError> {
        if text.len() > MAX_TEXT_BYTES {
            return Err(SessionError::new(
                FailureKind::InvalidRequest,
                format!("the text is longer than {MAX_TEXT_BYTES} bytes"),
            ));
        }
        let entry = self.entry(local_id)?;
        let Some(control) = entry.with(|state| state.control.clone()) else {
            return Err(not_connected());
        };
        let (reply, answer) = oneshot::channel();
        control
            .send(Command::SendText { text, reply })
            .await
            .map_err(|_| not_connected())?;
        answer.await.unwrap_or_else(|_| Err(not_connected()))
    }

    async fn send_control(&self, local_id: u64, message: Message) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        let Some(control) = entry.with(|state| state.control.clone()) else {
            return Err(not_connected());
        };
        let (reply, answer) = oneshot::channel();
        control
            .send(Command::Send {
                message: Box::new(message),
                reply,
            })
            .await
            .map_err(|_| not_connected())?;
        answer.await.unwrap_or_else(|_| Err(not_connected()))
    }

    /// Sends a non-fatal diagnostic to one authenticated session. It does
    /// not broadcast, grant permissions, or end the session. The application
    /// must select the authorised recipient and must not include secrets or
    /// input contents. Existing TSRP Error messages carry the notice.
    pub async fn send_notice(&self, local_id: u64, message: String) -> Result<(), SessionError> {
        if message.len() > MAX_REASON_BYTES {
            return Err(SessionError::new(
                FailureKind::InvalidRequest,
                format!("the notice is longer than {MAX_REASON_BYTES} bytes"),
            ));
        }
        let entry = self.entry(local_id)?;
        let Some(control) = entry.with(|state| state.control.clone()) else {
            return Err(not_connected());
        };
        let (reply, answer) = oneshot::channel();
        control
            .send(Command::Notice { message, reply })
            .await
            .map_err(|_| not_connected())?;
        answer.await.unwrap_or_else(|_| Err(not_connected()))
    }

    /// Asks the peer to share its screen (or changes a running stream; with
    /// `keyframe` set the next picture decodes on its own).
    pub async fn request_video(
        &self,
        local_id: u64,
        request: VideoRequest,
    ) -> Result<(), SessionError> {
        if request.display == VideoRequest::ALL_DISPLAYS
            && !self.entry(local_id)?.with(|state| {
                state
                    .peer_capabilities
                    .contains(tsremote_protocol::Capabilities::HOST_DISPLAYS)
            })
        {
            return Err(SessionError::new(
                FailureKind::UnsupportedVersion,
                "被控端不支持多屏合成，请更新两端程序和后台。",
            ));
        }
        self.send_control(local_id, Message::VideoRequest(request))
            .await?;
        self.entry(local_id)?
            .with(|state| state.video_active = true);
        Ok(())
    }

    /// Ends screen sharing on the session, from either side.
    pub async fn stop_video(&self, local_id: u64) -> Result<(), SessionError> {
        self.entry(local_id)?
            .with(|state| state.video_active = false);
        self.send_control(local_id, Message::VideoStop(VideoStop {}))
            .await
    }

    pub async fn configure_desktop(
        &self,
        local_id: u64,
        request: tsremote_protocol::message::DesktopConfigure,
    ) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        let (capabilities, viewing, permissions, active) = entry.with(|state| {
            (
                state.peer_capabilities,
                state.video_active,
                state.info.permissions,
                state.info.state.is_active(),
            )
        });
        if entry.direction != Direction::Outgoing || !active || !viewing {
            return Err(SessionError::new(
                FailureKind::InvalidRequest,
                "请先打开该设备的远控画面，再修改被控端显示设置。",
            ));
        }
        if !permissions.contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT) {
            return Err(SessionError::new(
                FailureKind::PermissionDenied,
                "修改被控端分辨率需要画面及键鼠控制权限。",
            ));
        }
        if !capabilities.contains(tsremote_protocol::Capabilities::DESKTOP_SETTINGS) {
            return Err(SessionError::new(
                FailureKind::UnsupportedVersion,
                "被控端版本尚不支持实际分辨率与防休眠设置，请更新两端程序和后台。",
            ));
        }
        self.send_control(local_id, Message::DesktopConfigure(request))
            .await
    }

    pub async fn send_desktop_state(
        &self,
        local_id: u64,
        mut state: tsremote_protocol::message::DesktopState,
    ) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        if !entry.with(|s| {
            s.peer_capabilities
                .contains(tsremote_protocol::Capabilities::DESKTOP_SETTINGS)
        }) {
            return Ok(());
        }
        if !entry.with(|s| {
            s.peer_capabilities
                .contains(tsremote_protocol::Capabilities::EXTENDED_DISPLAY_MODES)
        }) {
            // Older peers enforce 256 entries and a 4 KiB body. Preserve the
            // current mode and each resolution before filling refresh variants.
            let mut legacy = vec![state.current];
            for mode in &state.supported {
                if legacy.len() == 256 {
                    break;
                }
                if !legacy
                    .iter()
                    .any(|m| m.width == mode.width && m.height == mode.height)
                {
                    legacy.push(*mode);
                }
            }
            for mode in &state.supported {
                if legacy.len() == 256 {
                    break;
                }
                if !legacy.contains(mode) {
                    legacy.push(*mode);
                }
            }
            legacy.sort_unstable();
            state.supported = legacy;
        }
        self.send_control(local_id, Message::DesktopState(state))
            .await
    }

    /// Sets a host security policy only for an active, authorized outgoing view.
    pub async fn configure_security(
        &self,
        local_id: u64,
        request: tsremote_protocol::message::SecurityConfigure,
    ) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        let (capabilities, viewing, permissions, active) = entry.with(|state| {
            (
                state.peer_capabilities,
                state.video_active,
                state.info.permissions,
                state.info.state.is_active(),
            )
        });
        if entry.direction != Direction::Outgoing || !active || !viewing {
            return Err(SessionError::new(
                FailureKind::InvalidRequest,
                "请先打开该设备的远控画面，再修改被控端安全设置。",
            ));
        }
        if !permissions.contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT) {
            return Err(SessionError::new(
                FailureKind::PermissionDenied,
                "修改被控端安全设置需要画面及键鼠控制权限。",
            ));
        }
        if !capabilities.contains(tsremote_protocol::Capabilities::REMOTE_SECURITY) {
            return Err(SessionError::new(
                FailureKind::UnsupportedVersion,
                "被控端版本尚不支持远控安全设置，请更新两端程序和后台。",
            ));
        }
        self.send_control(local_id, Message::SecurityConfigure(request))
            .await
    }

    pub async fn send_security_state(
        &self,
        local_id: u64,
        state: tsremote_protocol::message::SecurityState,
    ) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        if !entry.with(|s| {
            s.peer_capabilities
                .contains(tsremote_protocol::Capabilities::REMOTE_SECURITY)
        }) {
            return Ok(());
        }
        self.send_control(local_id, Message::SecurityState(state))
            .await
    }

    /// Per-view devices policy needs both control and audio permission.
    pub async fn configure_host_devices(
        &self,
        local_id: u64,
        request: tsremote_protocol::message::HostDevicesConfigure,
    ) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        let (capabilities, viewing, permissions, active) = entry.with(|state| {
            (
                state.peer_capabilities,
                state.video_active,
                state.info.permissions,
                state.info.state.is_active(),
            )
        });
        if entry.direction != Direction::Outgoing || !active || !viewing {
            return Err(SessionError::new(
                FailureKind::InvalidRequest,
                "请先打开该设备的远控画面，再修改被控端设备设置。",
            ));
        }
        if !permissions
            .contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT | Permissions::AUDIO)
        {
            return Err(SessionError::new(
                FailureKind::PermissionDenied,
                "修改被控端设备需要画面、键鼠和声音权限。",
            ));
        }
        if !capabilities.contains(tsremote_protocol::Capabilities::HOST_DEVICES) {
            return Err(SessionError::new(
                FailureKind::UnsupportedVersion,
                "被控端尚不支持音响静音与虚拟屏幕设置，请更新两端程序和后台。",
            ));
        }
        self.send_control(local_id, Message::HostDevicesConfigure(request))
            .await
    }

    pub async fn send_host_devices_state(
        &self,
        local_id: u64,
        state: tsremote_protocol::message::HostDevicesState,
    ) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        if !entry.with(|s| {
            s.peer_capabilities
                .contains(tsremote_protocol::Capabilities::HOST_DEVICES)
        }) {
            return Ok(());
        }
        self.send_control(local_id, Message::HostDevicesState(state))
            .await
    }

    /// Display changes require the active viewer and input permission.
    pub async fn configure_host_display(
        &self,
        local_id: u64,
        request: tsremote_protocol::message::HostDisplayConfigure,
    ) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        let (capabilities, viewing, permissions, active) = entry.with(|state| {
            (
                state.peer_capabilities,
                state.video_active,
                state.info.permissions,
                state.info.state.is_active(),
            )
        });
        if entry.direction != Direction::Outgoing || !active || !viewing {
            return Err(SessionError::new(
                FailureKind::InvalidRequest,
                "请先打开远控画面，再修改显示设置。",
            ));
        }
        if !permissions.contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT) {
            return Err(SessionError::new(
                FailureKind::PermissionDenied,
                "修改显示设置需要画面与键鼠权限。",
            ));
        }
        if !capabilities.contains(tsremote_protocol::Capabilities::HOST_DISPLAYS) {
            return Err(SessionError::new(
                FailureKind::UnsupportedVersion,
                "被控端不支持多屏设置，请更新两端程序和后台。",
            ));
        }
        self.send_control(local_id, Message::HostDisplayConfigure(request))
            .await
    }

    pub async fn send_host_display_state(
        &self,
        local_id: u64,
        state: tsremote_protocol::message::HostDisplayState,
    ) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        if !entry.with(|s| {
            s.peer_capabilities
                .contains(tsremote_protocol::Capabilities::HOST_DISPLAYS)
        }) {
            return Ok(());
        }
        self.send_control(local_id, Message::HostDisplayState(state))
            .await
    }

    /// Install only the host's own pinned driver; the peer cannot supply a path.
    pub async fn install_virtual_display(&self, local_id: u64) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        let (capabilities, viewing, permissions, active) = entry.with(|state| {
            (
                state.peer_capabilities,
                state.video_active,
                state.info.permissions,
                state.info.state.is_active(),
            )
        });
        if entry.direction != Direction::Outgoing || !active || !viewing {
            return Err(SessionError::new(
                FailureKind::InvalidRequest,
                "请先打开该设备的远控画面，再安装被控端虚拟显示驱动。",
            ));
        }
        if !permissions.contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT) {
            return Err(SessionError::new(
                FailureKind::PermissionDenied,
                "安装被控端虚拟显示驱动需要画面和键鼠权限。",
            ));
        }
        if !capabilities.contains(tsremote_protocol::Capabilities::VIRTUAL_DISPLAY_INSTALL) {
            return Err(SessionError::new(
                FailureKind::UnsupportedVersion,
                "被控端尚不支持远程安装虚拟显示驱动，请更新被控端程序和后台。",
            ));
        }
        self.send_control(local_id, Message::VirtualDisplayInstall)
            .await
    }

    pub async fn send_virtual_display_install_result(
        &self,
        local_id: u64,
        result: tsremote_protocol::message::VirtualDisplayInstallResult,
    ) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        if entry.direction != Direction::Incoming {
            return Err(SessionError::new(
                FailureKind::InvalidRequest,
                "only the controlled device can report installation results",
            ));
        }
        if !entry.with(|state| {
            state
                .peer_capabilities
                .contains(tsremote_protocol::Capabilities::VIRTUAL_DISPLAY_INSTALL)
        }) {
            return Ok(());
        }
        self.send_control(local_id, Message::VirtualDisplayInstallResult(result))
            .await
    }

    /// Sends keyboard and mouse events to the peer.
    pub async fn send_input(
        &self,
        local_id: u64,
        events: Vec<InputEvent>,
    ) -> Result<(), SessionError> {
        self.send_control(local_id, Message::InputEvents(InputEvents { events }))
            .await
    }

    /// Sends text for the clipboard of the peer.
    pub async fn send_clipboard(&self, local_id: u64, text: String) -> Result<(), SessionError> {
        self.send_control(local_id, Message::Clipboard(ClipboardData { text }))
            .await
    }

    /// Describes this device's screen to the peer that views it.
    pub async fn send_screen_info(
        &self,
        local_id: u64,
        info: ScreenInfo,
    ) -> Result<(), SessionError> {
        self.send_control(local_id, Message::ScreenInfo(info)).await
    }

    /// Asks the peer, whose screen this device views, to send its sound as
    /// well (or to stop).
    pub async fn request_audio(&self, local_id: u64, enabled: bool) -> Result<(), SessionError> {
        self.send_control(local_id, Message::AudioRequest(AudioRequest { enabled }))
            .await
    }

    pub async fn configure_microphone(
        &self,
        local_id: u64,
        command: tsremote_protocol::message::MicrophoneCommand,
    ) -> Result<(), SessionError> {
        if !self.entry(local_id)?.with(|state| {
            state
                .peer_capabilities
                .contains(tsremote_protocol::Capabilities::MICROPHONE)
        }) {
            return Err(SessionError::protocol(
                "被控端版本不支持麦克风隧道，请更新两端。",
            ));
        }
        self.send_control(local_id, Message::MicrophoneConfigure(command))
            .await
    }

    pub async fn send_microphone_state(
        &self,
        local_id: u64,
        state: tsremote_protocol::message::MicrophoneState,
    ) -> Result<(), SessionError> {
        self.send_control(local_id, Message::MicrophoneState(state))
            .await
    }

    pub fn microphone_sender(&self, local_id: u64) -> Option<mpsc::Sender<Vec<u8>>> {
        self.entry(local_id)
            .ok()?
            .with(|state| state.microphone_out.clone())
    }

    /// Where to put AAC frames of this device's sound for the peer of the
    /// session. `None` while the session has no connection. Use `try_send`:
    /// sound must never wait.
    pub fn audio_sender(&self, local_id: u64) -> Option<mpsc::Sender<Vec<u8>>> {
        self.entry(local_id)
            .ok()?
            .with(|state| state.audio_out.clone())
    }

    /// The sound of the peer's device.
    pub fn subscribe_audio(&self, local_id: u64) -> Option<broadcast::Receiver<Arc<AudioFrame>>> {
        Some(
            self.entry(local_id)
                .ok()?
                .with(|state| state.audio_in.subscribe()),
        )
    }

    /// Files that peers send to this device. The application takes this
    /// once and decides what happens with each file; while nobody reads it,
    /// incoming files are refused.
    pub fn take_incoming_files(&self) -> Option<mpsc::Receiver<IncomingFile>> {
        self.inner
            .files_rx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// Starts sending a file to the peer of a session. `name` must be a
    /// plain file name; exactly `size` bytes have to follow.
    pub async fn send_file(
        &self,
        local_id: u64,
        name: String,
        size: u64,
    ) -> Result<FileSender, SessionError> {
        let entry = self.entry(local_id)?;
        let Some((connection, session_id)) = entry.with(|state| state.link.clone()) else {
            return Err(not_connected());
        };
        let offer = Message::FileOffer(FileOffer { name, size });
        let invalid = |e: &dyn std::fmt::Display| {
            SessionError::new(FailureKind::InvalidRequest, e.to_string())
        };
        offer.validate().map_err(|e| invalid(&e))?;
        let (mut writer, reader) = connection.open_control().await?;
        match writer.send(session_id, &offer).await {
            Ok(()) => Ok(FileSender::new(writer, reader, session_id, size)),
            Err(tsremote_network::NetworkError::Protocol(e)) => Err(invalid(&e)),
            Err(e) => Err(e.into()),
        }
    }

    /// Where to put pictures of this device's screen for the peer of the
    /// session. `None` while the session has no connection. Sending waits
    /// when the network is slower than the pictures arrive.
    pub fn video_sender(&self, local_id: u64) -> Option<mpsc::Sender<VideoPacket>> {
        self.entry(local_id)
            .ok()?
            .with(|state| state.video_out.clone())
    }

    /// Pictures of the peer's screen. A receiver that falls behind loses
    /// pictures and should ask for a key frame.
    pub fn subscribe_video(&self, local_id: u64) -> Option<broadcast::Receiver<Arc<VideoPacket>>> {
        Some(
            self.entry(local_id)
                .ok()?
                .with(|state| state.video_in.subscribe()),
        )
    }

    /// Ends a session on behalf of the local user.
    pub async fn close(&self, local_id: u64) -> Result<(), SessionError> {
        let entry = self.entry(local_id)?;
        self.close_entry(&entry, CloseReason::USER).await;
        Ok(())
    }

    async fn close_entry(&self, entry: &Arc<Entry>, reason: CloseReason) {
        match entry.with(|state| state.control.clone()) {
            Some(control) => {
                let _ = control
                    .send(Command::Close {
                        reason,
                        message: String::new(),
                    })
                    .await;
            }
            // Disconnected incoming session: nothing to notify.
            None => self
                .inner
                .finalize(entry, SessionError::from_local_close(reason)),
        }
    }

    /// Ends every session with `device`. Call after revoking its pairing so
    /// that the revocation takes effect immediately.
    pub async fn disconnect_device(&self, device: DeviceId, reason: CloseReason) -> usize {
        self.disconnect_matching(device, reason, false).await
    }

    /// Ends the sessions `device` opened to this device, leaving sessions
    /// this device opened to it untouched. Call after withdrawing its
    /// permission to connect.
    pub async fn disconnect_incoming(&self, device: DeviceId, reason: CloseReason) -> usize {
        self.disconnect_matching(device, reason, true).await
    }

    async fn disconnect_matching(
        &self,
        device: DeviceId,
        reason: CloseReason,
        incoming_only: bool,
    ) -> usize {
        let mut closed = 0;
        for entry in self.inner.entries() {
            if incoming_only && entry.direction != Direction::Incoming {
                continue;
            }
            if entry.with(|state| state.info.peer_device_id == device) {
                self.close_entry(&entry, reason).await;
                closed += 1;
            }
        }
        closed
    }

    /// Ends all sessions and refuses new ones. Waits up to `grace` for the
    /// sessions to close cleanly.
    pub async fn shutdown(&self, grace: Duration) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        for entry in self.inner.entries() {
            self.close_entry(&entry, CloseReason::SHUTDOWN).await;
        }
        let deadline = Instant::now() + grace;
        while !self.inner.table().is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
