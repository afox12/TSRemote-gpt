//! Public view of sessions and the events describing their life.

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};
use tsremote_core::{DeviceId, SessionId};
use tsremote_protocol::Permissions;
use tsremote_protocol::input::InputEvent;
use tsremote_protocol::message::{DesktopConfigure, DesktopState, ScreenInfo, VideoRequest};

use crate::error::SessionError;

/// One AAC frame of the peer's sound. Frames are numbered; a gap in the
/// numbers is sound that was lost on the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    pub sequence: u32,
    pub data: Vec<u8>,
}

/// Who opened the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// The remote device connected to this device.
    Incoming,
    /// This device connected to the remote device.
    Outgoing,
}

/// Life-cycle state of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionState {
    /// The first connection is being established.
    Connecting,
    /// Connected and authenticated.
    Active,
    /// (Outgoing) the connection was lost; a reconnect is in progress.
    Reconnecting { attempt: u32, retry_in_ms: u64 },
    /// (Incoming) the connection was lost; the session is kept for the peer
    /// to resume until the given time has passed.
    AwaitingPeer { remaining_ms: u64 },
    /// The session has ended.
    Closed { reason: SessionError },
}

impl SessionState {
    pub fn name(&self) -> &'static str {
        match self {
            SessionState::Connecting => "connecting",
            SessionState::Active => "active",
            SessionState::Reconnecting { .. } => "reconnecting",
            SessionState::AwaitingPeer { .. } => "awaiting-peer",
            SessionState::Closed { .. } => "closed",
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, SessionState::Active)
    }

    pub fn is_closed(&self) -> bool {
        matches!(self, SessionState::Closed { .. })
    }
}

/// Round-trip time measured with application-level heartbeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RttStats {
    pub last_micros: Option<u64>,
    pub min_micros: Option<u64>,
    pub max_micros: Option<u64>,
    /// Exponentially weighted moving average (weight 1/8, as in TCP).
    pub avg_micros: Option<u64>,
    pub samples: u64,
}

impl RttStats {
    pub(crate) fn record(&mut self, micros: u64) {
        self.last_micros = Some(micros);
        self.min_micros = Some(self.min_micros.map_or(micros, |m| m.min(micros)));
        self.max_micros = Some(self.max_micros.map_or(micros, |m| m.max(micros)));
        self.avg_micros = Some(match self.avg_micros {
            Some(avg) => (avg * 7 + micros) / 8,
            None => micros,
        });
        self.samples += 1;
    }
}

/// Snapshot of one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// Handle of the session on this device.
    pub local_id: u64,
    /// Identifier shared by both devices; zero until established.
    pub session_id: SessionId,
    pub direction: Direction,
    /// `interactive` or `probe`.
    pub purpose: String,
    pub peer_device_id: DeviceId,
    pub peer_name: String,
    pub peer_app_version: String,
    pub remote_addr: Option<SocketAddr>,
    #[serde(flatten)]
    pub state: SessionState,
    pub created_at_unix: u64,
    /// Start of the current connection.
    pub connected_at_unix: Option<u64>,
    /// The current connection resumed an earlier one.
    pub resumed: bool,
    /// Number of times the session moved to a new connection.
    pub reconnects: u32,
    pub rtt: RttStats,
    /// Smoothed round-trip time reported by QUIC.
    pub quic_rtt_micros: u64,
    pub heartbeats_sent: u64,
    pub heartbeats_acked: u64,
    /// Unreliable datagram probes sent and echoed (loss on the datagram path).
    pub probes_sent: u64,
    pub probes_acked: u64,
    pub texts_sent: u64,
    pub texts_received: u64,
    /// What the peer may do here (incoming) / what it granted us (outgoing).
    pub permissions: Permissions,
    /// Tailscale node the peer was verified as, when known.
    pub tailscale_node_id: Option<String>,
    pub tailscale_node_name: Option<String>,
}

/// Something that happened in the session layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SessionEvent {
    /// A session changed state or its statistics were refreshed.
    Updated { session: Box<SessionInfo> },
    /// A text message arrived.
    Text {
        local_id: u64,
        session_id: SessionId,
        peer_device_id: DeviceId,
        peer_name: String,
        seq: u64,
        text: String,
        received_at_unix_ms: u64,
    },
    /// A device was paired (in either direction).
    Paired {
        device_id: DeviceId,
        name: String,
        direction: Direction,
    },
    /// An incoming connection was turned away before a session existed.
    Rejected {
        remote: SocketAddr,
        device_id: Option<DeviceId>,
        reason: SessionError,
    },
    /// The peer asks to see this device's screen (already authorized).
    VideoRequested {
        local_id: u64,
        request: VideoRequest,
    },
    /// Screen sharing on this session ended, in either direction.
    VideoStopped { local_id: u64 },
    /// Authorized controller asks to change the actual Windows desktop.
    DesktopConfigure {
        local_id: u64,
        request: DesktopConfigure,
    },
    /// Read-back of the remote Windows desktop, separate from picture size.
    DesktopState { local_id: u64, state: DesktopState },
    SecurityConfigure {
        local_id: u64,
        request: tsremote_protocol::message::SecurityConfigure,
    },
    SecurityState {
        local_id: u64,
        state: tsremote_protocol::message::SecurityState,
    },
    HostDevicesConfigure {
        local_id: u64,
        request: tsremote_protocol::message::HostDevicesConfigure,
    },
    HostDevicesState {
        local_id: u64,
        state: tsremote_protocol::message::HostDevicesState,
    },
    HostDisplayConfigure {
        local_id: u64,
        request: tsremote_protocol::message::HostDisplayConfigure,
    },
    HostDisplayState {
        local_id: u64,
        state: tsremote_protocol::message::HostDisplayState,
    },
    /// Authorized request to run the controlled PC's bundled installer.
    VirtualDisplayInstall { local_id: u64 },
    VirtualDisplayInstallResult {
        local_id: u64,
        result: tsremote_protocol::message::VirtualDisplayInstallResult,
    },
    /// Keyboard and mouse events from the peer (already authorized).
    Input {
        local_id: u64,
        events: Vec<InputEvent>,
    },
    /// Text for this device's clipboard (already authorized). Never shown
    /// or logged.
    Clipboard {
        local_id: u64,
        /// The text comes from the device that controls this one (as
        /// opposed to the device this one controls).
        from_controller: bool,
        text: String,
    },
    /// The peer, which views this device's screen, wants to hear its
    /// sound as well, or no longer (already authorized).
    AudioRequested { local_id: u64, enabled: bool },
    MicrophoneConfigure {
        local_id: u64,
        command: tsremote_protocol::message::MicrophoneCommand,
    },
    MicrophoneState {
        local_id: u64,
        state: tsremote_protocol::message::MicrophoneState,
    },
    /// Already authorized voice data. The service consumes it before public
    /// event forwarding; microphone contents must never reach logs or clients.
    MicrophoneFrame {
        local_id: u64,
        sequence: u32,
        data: Vec<u8>,
    },
    /// The device whose screen is viewed describes it: its displays, the
    /// one being shared, the shape of the mouse pointer.
    ScreenInfo { local_id: u64, info: ScreenInfo },
    /// The peer reported a problem that does not end the session.
    Notice { local_id: u64, message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtt_statistics() {
        let mut rtt = RttStats::default();
        rtt.record(8000);
        assert_eq!(
            (rtt.last_micros, rtt.min_micros, rtt.avg_micros),
            (Some(8000), Some(8000), Some(8000))
        );
        rtt.record(16000);
        assert_eq!(rtt.min_micros, Some(8000));
        assert_eq!(rtt.max_micros, Some(16000));
        assert_eq!(rtt.avg_micros, Some(9000));
        assert_eq!(rtt.samples, 2);
    }

    #[test]
    fn state_is_flattened_into_the_session_json() {
        let state = SessionState::Reconnecting {
            attempt: 2,
            retry_in_ms: 500,
        };
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["state"], "reconnecting");
        assert_eq!(json["attempt"], 2);
        let back: SessionState = serde_json::from_value(json).unwrap();
        assert_eq!(back, state);
        assert_eq!(state.name(), "reconnecting");
        assert!(!state.is_active() && !state.is_closed());
    }
}
