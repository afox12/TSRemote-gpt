//! Messages of the control pipe (GUI / CLI ↔ service).

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};
use tsremote_core::DeviceId;
use tsremote_protocol::Permissions;
use tsremote_protocol::input::InputEvent;
use tsremote_session::{RttStats, SessionError, SessionEvent, SessionInfo};
use tsremote_tailscale::{ConnectionPath, Device};

use crate::media::VideoFrameMsg;

/// A request from a client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Request {
    GetStatus,
    /// Devices of the tailnet, annotated with pairing and session state.
    ListDevices {
        refresh: bool,
    },
    ListSessions,
    ListTrusted,
    /// Opens a session to a device (name, Tailscale address, node id or an
    /// explicit `ip:port`). With a pairing code the devices are paired first.
    Connect {
        target: String,
        pairing_code: Option<String>,
    },
    Disconnect {
        local_id: u64,
    },
    SendText {
        local_id: u64,
        text: String,
    },
    /// Measures the round-trip time to a paired device over QUIC.
    Ping {
        target: String,
        count: u32,
    },
    /// Makes this device accept one pairing; returns the code to show.
    StartPairing,
    CancelPairing,
    /// Removes a paired device and ends its sessions.
    Revoke {
        device: String,
    },
    /// Explicitly allows a Tailscale node to view and control this device.
    /// `device` accepts a stable node id before the first connection, or a
    /// known TS Remote key/name for compatibility.
    /// Permissions include audio, clipboard text and files.
    /// Denials persist through removal, rediscovery and restarts, and do not
    /// interrupt sessions this computer opened in the other direction.
    SetIncomingAllowed {
        device: String,
        allowed: bool,
    },
    /// Asks the remote device of an outgoing session to share its screen.
    /// Pictures arrive as [`ServerMessage::Video`] on this connection.
    StartVideo {
        local_id: u64,
        /// Which display of the remote device (0 = its first).
        #[serde(default)]
        display: u8,
        max_width: u16,
        fps: u8,
        bitrate_kbps: u32,
    },
    /// Ends screen sharing on a session.
    StopVideo {
        local_id: u64,
    },
    /// Temporary actual Windows mode and power settings for a remote view.
    ConfigureDesktop {
        local_id: u64,
        request: tsremote_protocol::message::DesktopConfigure,
    },
    /// Changes a security policy only while this client controls a remote view.
    ConfigureSecurity {
        local_id: u64,
        lock_on_end: bool,
    },
    ConfigureHostDevices {
        local_id: u64,
        request: tsremote_protocol::message::HostDevicesConfigure,
    },
    ConfigureHostDisplay {
        local_id: u64,
        request: tsremote_protocol::message::HostDisplayConfigure,
    },
    /// Install the bundled signed driver on the controlled computer.
    InstallVirtualDisplay {
        local_id: u64,
    },
    /// Sends keyboard and mouse events to the remote device.
    Input {
        local_id: u64,
        events: Vec<InputEvent>,
    },
    /// Switches the sound of the device whose screen is viewed on or off.
    /// Frames arrive as [`ServerMessage::Audio`] on the connection that
    /// views the screen.
    SetAudio {
        local_id: u64,
        enabled: bool,
    },
    ConfigureMicrophone {
        local_id: u64,
        command: tsremote_protocol::message::MicrophoneCommand,
    },
    MicrophoneFrame {
        local_id: u64,
        #[serde(with = "crate::media::b64")]
        data: Vec<u8>,
    },
    /// Text copied on this device, for the clipboard of the device whose
    /// screen is viewed on this session.
    Clipboard {
        local_id: u64,
        text: String,
    },
    /// Starts sending a file to the device of a session. This connection
    /// then carries the file ([`Request::FileData`], [`Request::FileEnd`])
    /// and nothing else; closing it abandons the transfer.
    FileBegin {
        local_id: u64,
        name: String,
        size: u64,
    },
    /// The next bytes of the file started on this connection.
    FileData {
        #[serde(with = "crate::media::b64")]
        data: Vec<u8>,
    },
    /// The file is complete; answered with [`Response::FileSaved`].
    FileEnd,
    /// Legacy IPC 1 subscription, retained so newer services can explain an upgrade.
    Subscribe,
    /// Subscribes only when this client can decode the service's event schema.
    SubscribeVersioned {
        ipc_version: u32,
    },
    /// Stops a service running in console mode.
    Shutdown,
    /// Accepts or refuses incoming connections. The window clears this while
    /// the program is not running, so no administrator prompt is needed.
    SetListening {
        enabled: bool,
    },
}

impl Request {
    /// Requests that only read state. Everything else changes it.
    pub fn is_read_only(&self) -> bool {
        matches!(
            self,
            Request::GetStatus
                | Request::ListDevices { .. }
                | Request::ListSessions
                | Request::ListTrusted
                | Request::Subscribe
                | Request::SubscribeVersioned { .. }
        )
    }

    pub fn name(&self) -> &'static str {
        match self {
            Request::GetStatus => "get_status",
            Request::ListDevices { .. } => "list_devices",
            Request::ListSessions => "list_sessions",
            Request::ListTrusted => "list_trusted",
            Request::Connect { .. } => "connect",
            Request::Disconnect { .. } => "disconnect",
            Request::SendText { .. } => "send_text",
            Request::Ping { .. } => "ping",
            Request::StartPairing => "start_pairing",
            Request::CancelPairing => "cancel_pairing",
            Request::Revoke { .. } => "revoke",
            Request::SetIncomingAllowed { .. } => "set_incoming_allowed",
            Request::Subscribe => "subscribe",
            Request::SubscribeVersioned { .. } => "subscribe_versioned",
            Request::StartVideo { .. } => "start_video",
            Request::StopVideo { .. } => "stop_video",
            Request::ConfigureDesktop { .. } => "configure_desktop",
            Request::ConfigureSecurity { .. } => "configure_security",
            Request::ConfigureHostDevices { .. } => "configure_host_devices",
            Request::ConfigureHostDisplay { .. } => "configure_host_display",
            Request::InstallVirtualDisplay { .. } => "install_virtual_display",
            Request::Input { .. } => "input",
            Request::Clipboard { .. } => "clipboard",
            Request::SetAudio { .. } => "set_audio",
            Request::ConfigureMicrophone { .. } => "configure_microphone",
            Request::MicrophoneFrame { .. } => "microphone_frame",
            Request::FileBegin { .. } => "file_begin",
            Request::FileData { .. } => "file_data",
            Request::FileEnd => "file_end",
            Request::Shutdown => "shutdown",
            Request::SetListening { .. } => "set_listening",
        }
    }
}

/// Envelope of a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientMessage {
    /// Chosen by the client; echoed in the reply.
    pub id: u64,
    pub request: Request,
}

/// A failed request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct IpcError {
    /// Stable machine readable category (`not_paired`, `access_denied`, ...).
    pub kind: String,
    pub message: String,
}

impl IpcError {
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            message: message.into(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_request", message)
    }

    pub fn access_denied(message: impl Into<String>) -> Self {
        Self::new("access_denied", message)
    }
}

impl From<SessionError> for IpcError {
    fn from(error: SessionError) -> Self {
        let kind = serde_json::to_value(error.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "internal".to_owned());
        Self {
            kind,
            message: error.message,
        }
    }
}

/// State of the QUIC listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ListenerView {
    Starting,
    Listening {
        addr: SocketAddr,
    },
    /// Not listening; the service retries periodically.
    Waiting {
        reason: String,
    },
}

/// What the service knows about Tailscale.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TailscaleView {
    /// Tailscale could be queried.
    pub available: bool,
    /// Why it could not, if so.
    pub error: Option<String>,
    /// `running`, `stopped`, `needs-login`, ...
    pub backend: String,
    pub hint: String,
    pub version: String,
    pub tailnet: Option<String>,
    pub self_name: Option<String>,
    pub self_address: Option<String>,
    pub self_node_id: Option<String>,
    pub peers_total: usize,
    pub peers_online: usize,
    pub health: Vec<String>,
}

/// Geometry of the interactive desktop as seen by the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DesktopView {
    pub primary_width: u32,
    pub primary_height: u32,
    pub virtual_width: u32,
    pub virtual_height: u32,
    pub monitor_count: u32,
    pub remote_session: bool,
    /// Whether the desktop agent itself runs with administrator rights.
    /// An elevated service does not imply an elevated desktop agent.
    #[serde(default)]
    pub elevated: bool,
    /// Installed SYSTEM helper can follow the UAC secure desktop.
    #[serde(default)]
    pub secure_desktop: bool,
}

/// State of the desktop agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AgentView {
    /// The service does not start agents (configuration).
    Disabled,
    /// No user is logged on to the console.
    NoInteractiveSession,
    /// The agent is being started.
    Starting { windows_session: u32 },
    Connected {
        windows_session: u32,
        process_id: u32,
        user: String,
        version: String,
        desktop: DesktopView,
        connected_at_unix: u64,
    },
    /// The agent could not be started or keeps failing.
    Failed { reason: String },
}

/// The pairing code is active; the code itself is never part of the status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingView {
    pub expires_in_secs: u64,
    pub attempts_left: u32,
}

/// Overall state of the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusInfo {
    pub ipc_version: u32,
    pub app_version: String,
    pub device_id: DeviceId,
    pub fingerprint: String,
    pub device_name: String,
    /// `service` (started by the service manager) or `console`.
    pub mode: String,
    pub instance: Option<String>,
    pub process_id: u32,
    pub uptime_secs: u64,
    pub data_dir: String,
    pub port: u16,
    pub bind: String,
    pub require_tailscale_identity: bool,
    pub listener: ListenerView,
    pub tailscale: TailscaleView,
    pub agent: AgentView,
    pub pairing: Option<PairingView>,
    pub sessions: usize,
    pub trusted_devices: usize,
}

/// A tailnet device with TS Remote specific annotations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceView {
    #[serde(flatten)]
    pub device: Device,
    /// A paired TS Remote device is bound to this Tailscale node.
    pub paired: bool,
    pub paired_device_id: Option<DeviceId>,
    /// This Tailscale node may open sessions to this device (default true
    /// for current peers, independent of whether its application key is known).
    pub incoming_allowed: bool,
    /// Local handle of a session with this device, if one exists.
    pub session_local_id: Option<u64>,
    pub session_state: Option<String>,
}

/// A session with the network path Tailscale currently uses for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    #[serde(flatten)]
    pub session: SessionInfo,
    pub path: ConnectionPath,
}

/// A paired device. Never contains the shared secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedView {
    pub device_id: DeviceId,
    pub fingerprint: String,
    pub name: String,
    pub paired_at_unix: u64,
    pub last_seen_unix: u64,
    pub permissions: Permissions,
    pub incoming_allowed: bool,
    pub tailscale_node_id: Option<String>,
    pub tailscale_name: Option<String>,
}

/// Result of [`Request::Ping`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingResult {
    pub peer_name: String,
    pub peer_device_id: DeviceId,
    pub remote_addr: Option<SocketAddr>,
    /// Round-trip time of application heartbeats over the QUIC stream.
    pub rtt: RttStats,
    pub quic_rtt_micros: u64,
    pub heartbeats_sent: u64,
    pub heartbeats_acked: u64,
    pub probes_sent: u64,
    pub probes_acked: u64,
    /// Path reported by Tailscale for the peer.
    pub path: ConnectionPath,
}

/// Result of [`Request::StartPairing`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingStarted {
    /// The code to read to the person at the other device.
    pub code: String,
    pub expires_in_secs: u64,
    pub max_attempts: u32,
}

/// A successful reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Response {
    Ok,
    Status(Box<StatusInfo>),
    Devices(Vec<DeviceView>),
    Sessions(Vec<SessionView>),
    Trusted(Vec<TrustedView>),
    Session(Box<SessionView>),
    TextSent {
        seq: u64,
    },
    Ping(Box<PingResult>),
    Pairing(PairingStarted),
    Revoked {
        device_id: DeviceId,
        name: String,
        sessions_closed: usize,
    },
    /// The remote device has the complete file; `message` says where.
    FileSaved {
        message: String,
    },
}

/// Something that happened in the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Event {
    Session(SessionEvent),
    /// Tailscale switched the path used for a session's peer.
    PathChanged {
        local_id: u64,
        peer_name: String,
        old: ConnectionPath,
        new: ConnectionPath,
    },
    Listener(ListenerView),
    Agent(AgentView),
    /// Input was rejected on this computer, or began working again. Never
    /// contains input contents, target window titles or typed text.
    InputStatus {
        blocked: bool,
        reason: Option<String>,
    },
    /// The list of paired devices changed.
    TrustChanged,
    /// Pairing mode was switched on or off.
    PairingChanged {
        active: bool,
    },
}

/// A message from the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub enum ServerMessage {
    Reply {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<Response>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<IpcError>,
    },
    Event {
        event: Box<Event>,
    },
    /// A picture of the remote screen of a session this client views.
    Video {
        local_id: u64,
        frame: VideoFrameMsg,
    },
    /// One AAC frame of the sound of the device this client views. A gap
    /// in `sequence` is sound that was lost.
    Audio {
        local_id: u64,
        sequence: u32,
        #[serde(with = "crate::media::b64")]
        data: Vec<u8>,
    },
    /// Text copied on the device whose screen this client views.
    Clipboard {
        local_id: u64,
        text: String,
    },
}

impl ServerMessage {
    pub fn reply(id: u64, result: Result<Response, IpcError>) -> Self {
        match result {
            Ok(response) => ServerMessage::Reply {
                id,
                ok: Some(response),
                error: None,
            },
            Err(error) => ServerMessage::Reply {
                id,
                ok: None,
                error: Some(error),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use tsremote_session::FailureKind;

    use super::*;

    #[test]
    fn requests_have_a_stable_json_form() {
        let json = serde_json::to_string(&ClientMessage {
            id: 3,
            request: Request::GetStatus,
        })
        .unwrap();
        assert_eq!(json, r#"{"id":3,"request":{"method":"get_status"}}"#);
        let json = serde_json::to_string(&Request::Connect {
            target: "laptop".into(),
            pairing_code: None,
        })
        .unwrap();
        assert_eq!(
            json,
            r#"{"method":"connect","params":{"target":"laptop","pairing_code":null}}"#
        );
    }

    #[test]
    fn every_request_round_trips() {
        let requests = [
            Request::GetStatus,
            Request::ListDevices { refresh: true },
            Request::ListSessions,
            Request::ListTrusted,
            Request::Connect {
                target: "a".into(),
                pairing_code: Some("12345678".into()),
            },
            Request::Disconnect { local_id: 1 },
            Request::SendText {
                local_id: 1,
                text: "hi\n".into(),
            },
            Request::Ping {
                target: "a".into(),
                count: 4,
            },
            Request::StartPairing,
            Request::CancelPairing,
            Request::Revoke { device: "a".into() },
            Request::SetIncomingAllowed {
                device: "a".into(),
                allowed: false,
            },
            Request::Subscribe,
            Request::SubscribeVersioned {
                ipc_version: crate::IPC_VERSION,
            },
            Request::Shutdown,
            Request::StartVideo {
                local_id: 1,
                display: 1,
                max_width: 1920,
                fps: 30,
                bitrate_kbps: 4000,
            },
            Request::StopVideo { local_id: 1 },
            Request::InstallVirtualDisplay { local_id: 1 },
            Request::Input {
                local_id: 1,
                events: vec![InputEvent::MouseMove { x: 1, y: 2 }],
            },
        ];
        let mut names = std::collections::HashSet::new();
        for request in requests {
            let json = serde_json::to_string(&request).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), request);
            assert!(json.contains(request.name()), "{json}");
            assert!(names.insert(request.name()));
        }
    }

    #[test]
    fn only_queries_are_read_only() {
        assert!(Request::GetStatus.is_read_only());
        assert!(Request::Subscribe.is_read_only());
        assert!(
            Request::SubscribeVersioned {
                ipc_version: crate::IPC_VERSION,
            }
            .is_read_only()
        );
        for request in [
            Request::StartPairing,
            Request::CancelPairing,
            Request::Shutdown,
            Request::InstallVirtualDisplay { local_id: 1 },
            Request::Revoke { device: "a".into() },
            Request::Connect {
                target: "a".into(),
                pairing_code: None,
            },
            Request::SendText {
                local_id: 1,
                text: String::new(),
            },
            Request::Ping {
                target: "a".into(),
                count: 1,
            },
            Request::Disconnect { local_id: 1 },
            Request::SetIncomingAllowed {
                device: "a".into(),
                allowed: true,
            },
        ] {
            assert!(!request.is_read_only(), "{request:?}");
        }
    }

    #[test]
    fn replies_round_trip() {
        let ok = ServerMessage::reply(1, Ok(Response::TextSent { seq: 9 }));
        let json = serde_json::to_string(&ok).unwrap();
        assert_eq!(
            json,
            r#"{"message":"reply","id":1,"ok":{"type":"text_sent","data":{"seq":9}}}"#
        );
        assert_eq!(serde_json::from_str::<ServerMessage>(&json).unwrap(), ok);

        let err = ServerMessage::reply(2, Err(IpcError::invalid("nope")));
        let json = serde_json::to_string(&err).unwrap();
        assert_eq!(serde_json::from_str::<ServerMessage>(&json).unwrap(), err);

        let event = ServerMessage::Event {
            event: Box::new(Event::PairingChanged { active: true }),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(serde_json::from_str::<ServerMessage>(&json).unwrap(), event);
    }

    #[test]
    fn session_errors_keep_their_kind() {
        let error: IpcError = SessionError::new(FailureKind::NotPaired, "not paired").into();
        assert_eq!(error, IpcError::new("not_paired", "not paired"));
    }

    #[test]
    fn unknown_methods_are_rejected() {
        assert!(serde_json::from_str::<Request>(r#"{"method":"format_disk"}"#).is_err());
    }
}
