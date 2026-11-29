//! The TSRP handshake on a fresh connection.
//!
//! ```text
//! initiator                                        acceptor
//!   ClientHello  ────────────────────────────────►  identity + version check,
//!                                                   Tailscale node check
//!                ◄────────────────────────────────  ServerHello
//!   either  AuthRequest ─────────────────────────►  proof of pairing secret
//!                ◄────────────────────────────────  AuthResponse
//!   or      PairRequest / PairResponse / PairConfirm / PairComplete
//!   SessionCreate ───────────────────────────────►  authorization
//!                ◄────────────────────────────────  SessionAccept
//! ```
//!
//! Every rejection is sent as an `Error` message before the connection is
//! closed, so the other side can tell the user what went wrong.

use std::time::Duration;

use tsremote_core::timeutil::unix_now_secs;
use tsremote_core::{DeviceId, SessionId};
use tsremote_network::{FrameReader, FrameWriter, NetworkError, PeerConnection};
use tsremote_protocol::extension::find_trace_id;
use tsremote_protocol::message::{
    AuthRequest, AuthResponse, ClientHello, ErrorMessage, PairComplete, PairConfirm, PairRequest,
    PairResponse, ResumeRequest, ServerHello, SessionAccept, SessionCreate, SessionPurpose,
};
use tsremote_protocol::{
    Capabilities, ErrorCode, Extension, Frame, Message, Permissions, Version, close_code,
};
use tsremote_security::auth::{self, AuthContext};
use tsremote_security::pairing::{ClientPairing, PairingContext, ServerPairing};
use tsremote_security::secret::PairingSecret;
use tsremote_security::{
    PairingCode, PairingError, PairingManager, TrustStore, TrustedDevice, random,
};

use crate::error::{FailureKind, SessionError};
use crate::verify::{NodeInfo, NodeVerifier};

/// Platform string announced in the hello messages.
const PLATFORM: &str = "windows";

/// How long a rejection may take to reach the peer before the connection is
/// closed anyway.
const FLUSH_TIMEOUT: Duration = Duration::from_millis(750);

/// The framed control stream of a connection.
pub(crate) struct Channel {
    pub writer: FrameWriter,
    pub reader: FrameReader,
}

impl Channel {
    pub async fn send(
        &mut self,
        session_id: SessionId,
        message: &Message,
    ) -> Result<(), SessionError> {
        self.writer
            .send(session_id, message)
            .await
            .map_err(SessionError::from)
    }

    pub async fn recv(&mut self) -> Result<Frame, SessionError> {
        match self.reader.recv().await {
            Ok(frame) => Ok(frame),
            Err(NetworkError::StreamFinished) => Err(SessionError::new(
                FailureKind::Network,
                "the remote device ended the connection during the handshake",
            )),
            Err(e) => Err(e.into()),
        }
    }

    /// Receives a message. A fatal `Error` from the peer becomes an `Err`.
    pub async fn recv_message(&mut self) -> Result<Message, SessionError> {
        let frame = self.recv().await?;
        match &frame.message {
            Message::Error(error) if error.fatal => Err(SessionError::from_peer(error)),
            _ => Ok(frame.message),
        }
    }

    /// Tells the peer why it is rejected, closes the connection and returns
    /// the corresponding local error.
    pub async fn reject(
        &mut self,
        connection: &PeerConnection,
        code: ErrorCode,
        message: &str,
    ) -> SessionError {
        let error = ErrorMessage::fatal(code, message);
        let _ = self
            .writer
            .send(SessionId::ZERO, &Message::Error(error.clone()))
            .await;
        self.writer.finish(FLUSH_TIMEOUT).await;
        let close = match code {
            ErrorCode::NOT_PAIRED
            | ErrorCode::AUTH_FAILED
            | ErrorCode::PERMISSION_DENIED
            | ErrorCode::TAILSCALE_IDENTITY
            | ErrorCode::IDENTITY_MISMATCH
            | ErrorCode::PAIRING_FAILED
            | ErrorCode::PAIRING_LOCKED
            | ErrorCode::PAIRING_EXPIRED
            | ErrorCode::PAIRING_UNAVAILABLE => close_code::UNAUTHORIZED,
            ErrorCode::LIMIT_REACHED => close_code::LIMIT,
            ErrorCode::SHUTTING_DOWN => close_code::SHUTDOWN,
            ErrorCode::TIMEOUT => close_code::TIMEOUT,
            _ => close_code::PROTOCOL_ERROR,
        };
        connection.close(close, code.name());
        let mut local = SessionError::from_peer(&error);
        local.message = message.to_owned();
        local
    }
}

fn unexpected(expected: &str, got: &Message) -> SessionError {
    SessionError::protocol(format!("expected {expected}, received {}", got.name()))
}

/// What the handshake learned about the peer.
#[derive(Debug, Clone)]
pub(crate) struct PeerDescriptor {
    pub device_id: DeviceId,
    pub name: String,
    pub app_version: String,
    #[allow(dead_code)] // Used once features beyond V0.1 are negotiated.
    pub capabilities: Capabilities,
}

/// Inputs of the initiator side.
pub(crate) struct ClientParams<'a> {
    pub device_id: DeviceId,
    pub device_name: &'a str,
    pub trust: &'a TrustStore,
    pub pairing_code: Option<&'a PairingCode>,
    pub purpose: SessionPurpose,
    pub resume: Option<ResumeRequest>,
    /// Tailscale node the connection was addressed to, when known.
    pub node: Option<&'a NodeInfo>,
    pub require_node: bool,
}

/// Result of the initiator side.
pub(crate) struct ClientOutcome {
    pub session_id: SessionId,
    pub accept: SessionAccept,
    pub server: PeerDescriptor,
    pub paired_now: bool,
}

fn node_mismatch(trusted: &TrustedDevice, node: Option<&NodeInfo>, require: bool) -> bool {
    match (require, trusted.tailscale_node_id.as_deref(), node) {
        (true, Some(bound), Some(node)) => bound != node.stable_id,
        _ => false,
    }
}

fn remember_tailnet(
    trust: &TrustStore,
    peer: &PeerDescriptor,
    node: &NodeInfo,
) -> Result<(), SessionError> {
    // A device that changed its application key has no record under the new
    // id; its permissions follow the Tailscale node it was paired through.
    let previous = trust.get(&peer.device_id).or_else(|| {
        trust
            .list()
            .into_iter()
            .find(|d| d.tailscale_node_id.as_deref() == Some(node.stable_id.as_str()))
    });
    trust
        .remember_tailnet(TrustedDevice {
            device_id: peer.device_id,
            name: peer.name.clone(),
            paired_at_unix: previous
                .as_ref()
                .map_or_else(unix_now_secs, |d| d.paired_at_unix),
            last_seen_unix: unix_now_secs(),
            permissions: previous
                .as_ref()
                .map_or(Permissions::granted_by_pairing(), |d| d.permissions),
            tailscale_node_id: Some(node.stable_id.clone()),
            tailscale_name: Some(node.name.clone()),
            // Tailnet authentication does not use this legacy pairing secret.
            secret: previous
                .map_or_else(|| PairingSecret::from_bytes(random::bytes()), |d| d.secret),
        })
        .map_err(|e| SessionError::new(FailureKind::TailscaleIdentity, e.to_string()))
}

/// Runs the handshake as the connecting device.
pub(crate) async fn client_handshake(
    connection: &PeerConnection,
    channel: &mut Channel,
    params: ClientParams<'_>,
) -> Result<ClientOutcome, SessionError> {
    let client_nonce: [u8; 32] = random::bytes();
    let hello = Message::ClientHello(ClientHello {
        min_version: Version::MIN_SUPPORTED,
        max_version: Version::CURRENT,
        device_id: params.device_id,
        device_name: params.device_name.to_owned(),
        app_version: tsremote_core::version::VERSION.to_owned(),
        platform: PLATFORM.to_owned(),
        capabilities: if params.require_node {
            Capabilities::current()
        } else {
            Capabilities::current().without(Capabilities::TAILNET_AUTH)
        },
        nonce: client_nonce,
    });
    let trace_id: [u8; 16] = random::bytes();
    channel
        .writer
        .send_with(
            Version::CURRENT,
            SessionId::ZERO,
            &hello,
            &[Extension::trace_id(trace_id)],
        )
        .await?;
    tracing::debug!(trace = %hex_short(&trace_id), "handshake started");

    let server_hello = match channel.recv_message().await? {
        Message::ServerHello(hello) => hello,
        other => return Err(unexpected("ServerHello", &other)),
    };
    let server_id = connection.peer_device_id();
    if server_hello.device_id != server_id {
        connection.close(close_code::PROTOCOL_ERROR, "identity mismatch");
        return Err(SessionError::new(
            FailureKind::IdentityMismatch,
            "the remote device claims an identity that differs from its TLS key",
        ));
    }
    if server_hello.version < Version::MIN_SUPPORTED || server_hello.version > Version::CURRENT {
        connection.close(close_code::PROTOCOL_ERROR, "version");
        return Err(SessionError::new(
            FailureKind::UnsupportedVersion,
            format!(
                "the remote device selected unsupported protocol {}",
                server_hello.version
            ),
        ));
    }
    let server = PeerDescriptor {
        device_id: server_id,
        name: server_hello.device_name.clone(),
        app_version: server_hello.app_version.clone(),
        capabilities: server_hello.capabilities,
    };

    let mut paired_now = false;
    if let Some(code) = params.pairing_code {
        if !server_hello.pairing_available {
            connection.close(close_code::NORMAL, "pairing unavailable");
            return Err(SessionError::new(
                FailureKind::PairingUnavailable,
                "pairing is not active on the remote device; start pairing there first",
            ));
        }
        let ctx = PairingContext {
            client_id: &params.device_id,
            server_id: &server_id,
            channel_binding: connection.channel_binding(),
        };
        let (pairing, message) = ClientPairing::start(code, &ctx);
        channel
            .send(
                SessionId::ZERO,
                &Message::PairRequest(PairRequest {
                    spake_message: message,
                }),
            )
            .await?;
        let response = match channel.recv_message().await? {
            Message::PairResponse(response) => response,
            other => return Err(unexpected("PairResponse", &other)),
        };
        let (secret, confirmation) =
            match pairing.finish(&ctx, &response.spake_message, &response.confirmation) {
                Ok(result) => result,
                Err(e) => {
                    // The remote side does not know the code we were given:
                    // either a typo or an impostor. Stop without revealing more.
                    connection.close(close_code::UNAUTHORIZED, "pairing failed");
                    return Err(match e {
                        PairingError::WrongCode => SessionError::new(
                            FailureKind::PairingFailed,
                            "the pairing code does not match the code shown on the remote device",
                        ),
                        other => other.into(),
                    });
                }
            };
        channel
            .send(
                SessionId::ZERO,
                &Message::PairConfirm(PairConfirm { confirmation }),
            )
            .await?;
        match channel.recv_message().await? {
            Message::PairComplete(PairComplete { .. }) => {}
            other => return Err(unexpected("PairComplete", &other)),
        }
        // Pairing lets *us* connect to the remote device. It does not let the
        // remote device connect here, so permissions granted earlier in that
        // direction are kept and none are added.
        let existing = params.trust.get(&server_id);
        let device = TrustedDevice {
            device_id: server_id,
            name: server.name.clone(),
            paired_at_unix: unix_now_secs(),
            last_seen_unix: unix_now_secs(),
            permissions: existing.map_or(Permissions::NONE, |d| d.permissions),
            tailscale_node_id: params.node.map(|n| n.stable_id.clone()),
            tailscale_name: params.node.map(|n| n.name.clone()),
            secret,
        };
        params.trust.add(device).map_err(|e| {
            SessionError::new(
                FailureKind::Internal,
                format!("cannot store the pairing: {e}"),
            )
        })?;
        paired_now = true;
    } else if params.require_node && server.capabilities.contains(Capabilities::TAILNET_AUTH) {
        let node = params.node.ok_or_else(|| {
            SessionError::new(
                FailureKind::TailscaleIdentity,
                "the remote Tailscale node was not verified",
            )
        })?;
        remember_tailnet(params.trust, &server, node)?;
        let secret = PairingSecret::from_bytes(*connection.channel_binding());
        let ctx = AuthContext {
            client_id: &params.device_id,
            server_id: &server_id,
            client_nonce: &client_nonce,
            server_nonce: &server_hello.nonce,
            channel_binding: connection.channel_binding(),
        };
        channel
            .send(
                SessionId::ZERO,
                &Message::AuthRequest(AuthRequest {
                    proof: auth::client_proof(&secret, &ctx),
                }),
            )
            .await?;
        let response = match channel.recv_message().await? {
            Message::AuthResponse(response) => response,
            other => return Err(unexpected("AuthResponse", &other)),
        };
        if !auth::verify_server_proof(&secret, &ctx, &response.proof) {
            connection.close(close_code::UNAUTHORIZED, "auth failed");
            return Err(SessionError::new(
                FailureKind::AuthFailed,
                "TLS channel proof failed",
            ));
        }
    } else {
        let Some(trusted) = params.trust.get(&server_id) else {
            connection.close(close_code::NORMAL, "not paired");
            return Err(SessionError::new(
                if params.require_node {
                    FailureKind::UnsupportedVersion
                } else {
                    FailureKind::NotPaired
                },
                if params.require_node {
                    "the remote background does not support direct Tailscale authorization; update TS Remote on both computers"
                } else {
                    "this device is not paired with the remote device"
                },
            ));
        };
        if node_mismatch(&trusted, params.node, params.require_node) {
            connection.close(close_code::UNAUTHORIZED, "tailscale identity");
            return Err(SessionError::new(
                FailureKind::TailscaleIdentity,
                "the remote device answers from a different Tailscale node than the one it was \
                 paired on; pair again if the device was reinstalled",
            ));
        }
        let ctx = AuthContext {
            client_id: &params.device_id,
            server_id: &server_id,
            client_nonce: &client_nonce,
            server_nonce: &server_hello.nonce,
            channel_binding: connection.channel_binding(),
        };
        let proof = auth::client_proof(&trusted.secret, &ctx);
        channel
            .send(
                SessionId::ZERO,
                &Message::AuthRequest(AuthRequest { proof }),
            )
            .await?;
        let response = match channel.recv_message().await? {
            Message::AuthResponse(response) => response,
            other => return Err(unexpected("AuthResponse", &other)),
        };
        if !auth::verify_server_proof(&trusted.secret, &ctx, &response.proof) {
            connection.close(close_code::UNAUTHORIZED, "auth failed");
            return Err(SessionError::new(
                FailureKind::AuthFailed,
                "the remote device could not prove that it is paired with this device",
            ));
        }
        let _ = params
            .trust
            .record_seen(&server_id, &server.name, unix_now_secs());
    }

    let mut resume = params.resume;
    for _ in 0..2 {
        let create = SessionCreate {
            purpose: params.purpose,
            resume: resume.take(),
        };
        let resuming = create.resume.is_some();
        channel
            .send(SessionId::ZERO, &Message::SessionCreate(create))
            .await?;
        let frame = channel.recv().await?;
        match frame.message {
            Message::SessionAccept(accept) => {
                if frame.header.session_id.is_zero() {
                    return Err(SessionError::protocol("SessionAccept without a session id"));
                }
                return Ok(ClientOutcome {
                    session_id: frame.header.session_id,
                    accept,
                    server,
                    paired_now,
                });
            }
            // The remote device no longer knows the session (it restarted or
            // the session expired): start a new one on the same connection.
            Message::Error(e) if !e.fatal && e.code == ErrorCode::SESSION_NOT_FOUND && resuming => {
            }
            Message::Error(e) => return Err(SessionError::from_peer(&e)),
            other => return Err(unexpected("SessionAccept", &other)),
        }
    }
    Err(SessionError::protocol(
        "the remote device refused to create a session",
    ))
}

/// Inputs of the acceptor side.
pub(crate) struct ServerParams<'a> {
    pub device_id: DeviceId,
    pub device_name: &'a str,
    pub trust: &'a TrustStore,
    pub pairing: &'a PairingManager,
    pub verifier: &'a dyn NodeVerifier,
    pub require_node: bool,
}

/// Result of the acceptor side up to (not including) session creation.
pub(crate) struct ServerAuth {
    pub peer: PeerDescriptor,
    pub permissions: Permissions,
    pub paired_now: bool,
    pub node: Option<NodeInfo>,
}

fn hex_short(bytes: &[u8]) -> String {
    bytes.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// Authenticates the connecting device (hello, node check, auth or pairing).
pub(crate) async fn server_authenticate(
    connection: &PeerConnection,
    channel: &mut Channel,
    params: ServerParams<'_>,
) -> Result<ServerAuth, SessionError> {
    let frame = channel.recv().await?;
    let hello = match frame.message {
        Message::ClientHello(hello) => hello,
        other => {
            let error = unexpected("ClientHello", &other);
            return Err(channel
                .reject(connection, ErrorCode::UNEXPECTED_MESSAGE, &error.message)
                .await);
        }
    };
    if let Some(trace) = find_trace_id(&frame.extensions) {
        tracing::debug!(trace = %hex_short(&trace), "handshake started by peer");
    }
    let peer_id = connection.peer_device_id();
    if hello.device_id != peer_id {
        return Err(channel
            .reject(
                connection,
                ErrorCode::IDENTITY_MISMATCH,
                "the claimed device id does not match the TLS key of the connection",
            )
            .await);
    }
    let Some(version) = Version::negotiate(
        Version::MIN_SUPPORTED,
        Version::CURRENT,
        hello.min_version,
        hello.max_version,
    ) else {
        return Err(channel
            .reject(
                connection,
                ErrorCode::UNSUPPORTED_VERSION,
                "no common protocol version",
            )
            .await);
    };

    // Which Tailscale node do the packets come from?
    let node = match params
        .verifier
        .verify(connection.remote_address().ip())
        .await
    {
        Ok(node) => node,
        Err(reason) if params.require_node => {
            tracing::warn!(%reason, "cannot verify the Tailscale node of a connection");
            return Err(channel
                .reject(
                    connection,
                    ErrorCode::TAILSCALE_IDENTITY,
                    "the Tailscale identity of the connection could not be verified",
                )
                .await);
        }
        Err(_) => None,
    };
    if params.require_node && node.is_none() {
        return Err(channel
            .reject(
                connection,
                ErrorCode::TAILSCALE_IDENTITY,
                "the connection does not come from a node of this tailnet",
            )
            .await);
    }
    if params.require_node
        && node
            .as_ref()
            .is_some_and(|n| !params.trust.tailnet_allowed(&n.stable_id))
    {
        return Err(channel
            .reject(
                connection,
                ErrorCode::PERMISSION_DENIED,
                "this Tailscale device is not allowed to control this computer",
            )
            .await);
    }

    let server_nonce: [u8; 32] = random::bytes();
    let server_hello = Message::ServerHello(ServerHello {
        version,
        device_id: params.device_id,
        device_name: params.device_name.to_owned(),
        app_version: tsremote_core::version::VERSION.to_owned(),
        platform: PLATFORM.to_owned(),
        capabilities: if params.require_node {
            Capabilities::current()
        } else {
            Capabilities::current().without(Capabilities::TAILNET_AUTH)
        },
        nonce: server_nonce,
        paired: params.trust.contains(&peer_id),
        pairing_available: params.pairing.is_active(),
    });
    channel.send(SessionId::ZERO, &server_hello).await?;

    let peer = PeerDescriptor {
        device_id: peer_id,
        name: hello.device_name.clone(),
        app_version: hello.app_version.clone(),
        capabilities: hello.capabilities,
    };

    match channel.recv_message().await? {
        Message::AuthRequest(request)
            if params.require_node && peer.capabilities.contains(Capabilities::TAILNET_AUTH) =>
        {
            let verified_node = node.as_ref().expect("required node was checked above");
            if let Err(error) = remember_tailnet(params.trust, &peer, verified_node) {
                return Err(channel
                    .reject(connection, ErrorCode::TAILSCALE_IDENTITY, &error.message)
                    .await);
            }
            let secret = PairingSecret::from_bytes(*connection.channel_binding());
            let ctx = AuthContext {
                client_id: &peer_id,
                server_id: &params.device_id,
                client_nonce: &hello.nonce,
                server_nonce: &server_nonce,
                channel_binding: connection.channel_binding(),
            };
            if !auth::verify_client_proof(&secret, &ctx, &request.proof) {
                return Err(channel
                    .reject(
                        connection,
                        ErrorCode::AUTH_FAILED,
                        "TLS channel proof failed",
                    )
                    .await);
            }
            let permissions = Permissions::granted_by_pairing();
            channel
                .send(
                    SessionId::ZERO,
                    &Message::AuthResponse(AuthResponse {
                        proof: auth::server_proof(&secret, &ctx),
                        granted: permissions,
                    }),
                )
                .await?;
            Ok(ServerAuth {
                peer,
                permissions,
                paired_now: false,
                node,
            })
        }
        Message::AuthRequest(request) => {
            let Some(trusted) = params.trust.get(&peer_id) else {
                return Err(channel
                    .reject(
                        connection,
                        ErrorCode::NOT_PAIRED,
                        "this device is not paired with the connecting device",
                    )
                    .await);
            };
            if node_mismatch(&trusted, node.as_ref(), params.require_node) {
                return Err(channel
                    .reject(
                        connection,
                        ErrorCode::TAILSCALE_IDENTITY,
                        "the device connects from a different Tailscale node than the one it was \
                         paired on",
                    )
                    .await);
            }
            let ctx = AuthContext {
                client_id: &peer_id,
                server_id: &params.device_id,
                client_nonce: &hello.nonce,
                server_nonce: &server_nonce,
                channel_binding: connection.channel_binding(),
            };
            if !auth::verify_client_proof(&trusted.secret, &ctx, &request.proof) {
                return Err(channel
                    .reject(connection, ErrorCode::AUTH_FAILED, "authentication failed")
                    .await);
            }
            let response = Message::AuthResponse(AuthResponse {
                proof: auth::server_proof(&trusted.secret, &ctx),
                granted: trusted.permissions,
            });
            channel.send(SessionId::ZERO, &response).await?;
            let _ = params
                .trust
                .record_seen(&peer_id, &peer.name, unix_now_secs());
            Ok(ServerAuth {
                peer,
                permissions: trusted.permissions,
                paired_now: false,
                node,
            })
        }
        Message::PairRequest(request) => {
            let attempt = match params.pairing.begin_attempt() {
                Ok(attempt) => attempt,
                Err(e) => {
                    let code = match e {
                        PairingError::Expired => ErrorCode::PAIRING_EXPIRED,
                        PairingError::Locked => ErrorCode::PAIRING_LOCKED,
                        _ => ErrorCode::PAIRING_UNAVAILABLE,
                    };
                    return Err(channel.reject(connection, code, &e.to_string()).await);
                }
            };
            let ctx = PairingContext {
                client_id: &peer_id,
                server_id: &params.device_id,
                channel_binding: connection.channel_binding(),
            };
            let failed = |locked: bool| {
                if locked {
                    (
                        ErrorCode::PAIRING_LOCKED,
                        "too many failed attempts; the code was invalidated",
                    )
                } else {
                    (ErrorCode::PAIRING_FAILED, "pairing failed")
                }
            };
            let (pairing, message, confirmation) =
                match ServerPairing::respond(&attempt.code, &ctx, &request.spake_message) {
                    Ok(result) => result,
                    Err(_) => {
                        let (code, text) = failed(params.pairing.attempt_failed(&attempt));
                        return Err(channel.reject(connection, code, text).await);
                    }
                };
            let response = Message::PairResponse(PairResponse {
                spake_message: message,
                confirmation,
            });
            if let Err(e) = channel.send(SessionId::ZERO, &response).await {
                params.pairing.attempt_failed(&attempt);
                return Err(e);
            }
            // A peer that guessed wrong learns so from our confirmation and
            // simply disconnects; that must count as a failed attempt too.
            let confirm = match channel.recv_message().await {
                Ok(Message::PairConfirm(confirm)) => confirm,
                Ok(other) => {
                    params.pairing.attempt_failed(&attempt);
                    let error = unexpected("PairConfirm", &other);
                    return Err(channel
                        .reject(connection, ErrorCode::UNEXPECTED_MESSAGE, &error.message)
                        .await);
                }
                Err(_) => {
                    params.pairing.attempt_failed(&attempt);
                    return Err(SessionError::new(
                        FailureKind::PairingFailed,
                        "the connecting device abandoned the pairing (wrong code)",
                    ));
                }
            };
            let secret = match pairing.finish(&confirm.confirmation) {
                Ok(secret) => secret,
                Err(_) => {
                    let (code, text) = failed(params.pairing.attempt_failed(&attempt));
                    return Err(channel.reject(connection, code, text).await);
                }
            };
            if !params.pairing.attempt_succeeded(&attempt) {
                return Err(channel
                    .reject(
                        connection,
                        ErrorCode::PAIRING_EXPIRED,
                        "the pairing code is no longer valid",
                    )
                    .await);
            }
            let existing = params.trust.get(&peer_id);
            let permissions = existing
                .map_or(Permissions::NONE, |d| d.permissions)
                .union(Permissions::granted_by_pairing());
            let device = TrustedDevice {
                device_id: peer_id,
                name: peer.name.clone(),
                paired_at_unix: unix_now_secs(),
                last_seen_unix: unix_now_secs(),
                permissions,
                tailscale_node_id: node.as_ref().map(|n| n.stable_id.clone()),
                tailscale_name: node.as_ref().map(|n| n.name.clone()),
                secret,
            };
            if let Err(e) = params.trust.add(device) {
                tracing::error!(error = %e, "cannot store a new pairing");
                return Err(channel
                    .reject(
                        connection,
                        ErrorCode::INTERNAL,
                        "the pairing could not be stored",
                    )
                    .await);
            }
            channel
                .send(
                    SessionId::ZERO,
                    &Message::PairComplete(PairComplete {
                        granted: permissions,
                    }),
                )
                .await?;
            Ok(ServerAuth {
                peer,
                permissions,
                paired_now: true,
                node,
            })
        }
        other => {
            let error = unexpected("AuthRequest or PairRequest", &other);
            Err(channel
                .reject(connection, ErrorCode::UNEXPECTED_MESSAGE, &error.message)
                .await)
        }
    }
}
