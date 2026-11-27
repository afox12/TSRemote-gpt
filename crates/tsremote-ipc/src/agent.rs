//! Messages of the agent pipe (desktop agent ↔ service).

use serde::{Deserialize, Serialize};

use tsremote_protocol::input::InputEvent;
use tsremote_protocol::message::{ScreenInfo, VideoRequest};

use crate::control::DesktopView;
use crate::media::VideoFrameMsg;

/// Messages sent by the desktop agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentMessage {
    /// First message after connecting.
    Hello {
        ipc_version: u32,
        app_version: String,
        process_id: u32,
        /// Windows session the agent runs in.
        windows_session: u32,
        desktop: DesktopView,
    },
    /// The desktop geometry changed (resolution, monitors).
    DesktopChanged { desktop: DesktopView },
    /// Answer to [`ServiceMessage::Ping`].
    Pong { nonce: u64 },
    /// One encoded picture of the desktop.
    Video { frame: VideoFrameMsg },
    /// Screen capture could not start or stopped with an error.
    CaptureFailed { reason: String },
    /// Text was copied on the desktop while its screen is shared.
    Clipboard { text: String },
    /// The displays of the desktop, the one being shared and the shape of
    /// the mouse pointer; sent when sharing starts and when any of it
    /// changes.
    ScreenInfo { info: ScreenInfo },
    /// One AAC frame of the sound of the desktop.
    Audio {
        #[serde(with = "crate::media::b64")]
        data: Vec<u8>,
    },
    /// A file was saved (`message` says where) or could not be.
    FileDone { id: u64, ok: bool, message: String },
}

/// Messages sent by the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServiceMessage {
    /// The agent was accepted.
    Welcome {
        ipc_version: u32,
        app_version: String,
        device_name: String,
    },
    /// The agent was refused; the service closes the pipe afterwards.
    Rejected { reason: String },
    /// Liveness check; must be answered with [`AgentMessage::Pong`].
    Ping { nonce: u64 },
    /// Current activity of the service, kept in sync with the agent.
    State {
        active_sessions: u32,
        peers: Vec<String>,
    },
    /// Start sharing the desktop, change the parameters of a running
    /// capture, or (with `keyframe`) send a picture that decodes on its own.
    StartCapture { request: VideoRequest },
    /// Stop sharing the desktop.
    StopCapture,
    /// Perform keyboard and mouse events.
    Input { events: Vec<InputEvent> },
    /// Start sending the sound of the desktop.
    StartAudio,
    /// Stop sending the sound.
    StopAudio,
    /// Put this text on the clipboard of the desktop.
    SetClipboard { text: String },
    /// A device sends a file: prepare to save it.
    FileBegin {
        id: u64,
        name: String,
        size: u64,
        /// Name of the sending device.
        from: String,
    },
    /// The next bytes of a file.
    FileData {
        id: u64,
        #[serde(with = "crate::media::b64")]
        data: Vec<u8>,
    },
    /// The file is complete: save it and answer with `FileDone`.
    FileEnd { id: u64 },
    /// The transfer was cut short: discard what was received.
    FileAbort { id: u64 },
    /// The agent must exit.
    Shutdown { reason: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let hello = AgentMessage::Hello {
            ipc_version: 1,
            app_version: "0.1.0".into(),
            process_id: 4242,
            windows_session: 1,
            desktop: DesktopView {
                primary_width: 1920,
                primary_height: 1080,
                monitor_count: 1,
                ..Default::default()
            },
        };
        let json = serde_json::to_string(&hello).unwrap();
        assert!(json.starts_with(r#"{"type":"hello""#), "{json}");
        assert_eq!(serde_json::from_str::<AgentMessage>(&json).unwrap(), hello);

        for message in [
            ServiceMessage::Welcome {
                ipc_version: 1,
                app_version: "0.1.0".into(),
                device_name: "d".into(),
            },
            ServiceMessage::Rejected { reason: "r".into() },
            ServiceMessage::Ping { nonce: 7 },
            ServiceMessage::State {
                active_sessions: 2,
                peers: vec!["laptop".into()],
            },
            ServiceMessage::Shutdown {
                reason: "stop".into(),
            },
        ] {
            let json = serde_json::to_string(&message).unwrap();
            assert_eq!(
                serde_json::from_str::<ServiceMessage>(&json).unwrap(),
                message
            );
        }
    }
}
