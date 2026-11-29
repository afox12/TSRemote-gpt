//! TSRP messages.
//!
//! Message bodies are encoded with `postcard`. The layouts of `ClientHello`
//! and `ServerHello` are frozen for protocol major version 1 because they are
//! exchanged before a version has been negotiated; anything added to them
//! later must travel in the extension block.

use serde::{Deserialize, Serialize};
use tsremote_core::{DeviceId, SessionId};

use crate::error::ProtocolError;
use crate::input::{InputEvent, MAX_EVENTS};
use crate::limits::{
    MAX_CLIPBOARD_BYTES, MAX_CLIPBOARD_PAYLOAD, MAX_CONTROL_PAYLOAD, MAX_DEVICE_NAME_BYTES,
    MAX_DEVICE_NAME_CHARS, MAX_DISPLAYS, MAX_FILE_CHUNK, MAX_FILE_CHUNK_PAYLOAD,
    MAX_FILE_NAME_BYTES, MAX_HANDSHAKE_PAYLOAD, MAX_PLATFORM_BYTES, MAX_REASON_BYTES,
    MAX_SMALL_PAYLOAD, MAX_SPAKE_MESSAGE_BYTES, MAX_TEXT_BYTES, MAX_VERSION_STRING_BYTES,
    MAX_VIDEO_DATA, MAX_VIDEO_PAYLOAD,
};
use crate::types::{Capabilities, CloseReason, ErrorCode, Permissions};
use crate::version::Version;

/// Length of nonces, proofs, confirmations and resume tokens.
pub const TOKEN_LEN: usize = 32;

/// Assigned message types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum MessageType {
    ClientHello = 0x0001,
    ServerHello = 0x0002,
    AuthRequest = 0x0010,
    AuthResponse = 0x0011,
    PairRequest = 0x0020,
    PairResponse = 0x0021,
    PairConfirm = 0x0022,
    PairComplete = 0x0023,
    SessionCreate = 0x0030,
    SessionAccept = 0x0031,
    SessionClose = 0x0032,
    Heartbeat = 0x0040,
    HeartbeatResponse = 0x0041,
    Text = 0x0050,
    VideoRequest = 0x0100,
    VideoPacket = 0x0101,
    VideoStop = 0x0102,
    ScreenInfo = 0x0103,
    DesktopConfigure = 0x0104,
    DesktopState = 0x0105,
    SecurityConfigure = 0x0106,
    SecurityState = 0x0107,
    HostDevicesConfigure = 0x0108,
    HostDevicesState = 0x0109,
    VirtualDisplayInstall = 0x010A,
    VirtualDisplayInstallResult = 0x010B,
    HostDisplayConfigure = 0x010C,
    HostDisplayState = 0x010D,
    InputEvents = 0x0110,
    AudioRequest = 0x0120,
    MicrophoneConfigure = 0x0121,
    MicrophoneState = 0x0122,
    Clipboard = 0x0130,
    FileOffer = 0x0140,
    FileChunk = 0x0141,
    FileEnd = 0x0142,
    FileResult = 0x0143,
    Error = 0x00FF,
}

/// Message types reserved for later versions. They are recognised so that a
/// peer sending them gets a precise error, but they are not implemented.
pub mod reserved {
    /// Fetching a file from the peer.
    pub const FILE_REQUEST: u16 = 0x0144;

    /// All reserved type numbers with their names.
    pub const ALL: [(u16, &str); 1] = [(FILE_REQUEST, "FileRequest")];

    pub fn is_reserved(raw: u16) -> bool {
        ALL.iter().any(|(code, _)| *code == raw)
    }
}

impl MessageType {
    /// Every implemented message type.
    pub const ALL: [MessageType; 38] = [
        MessageType::ClientHello,
        MessageType::ServerHello,
        MessageType::AuthRequest,
        MessageType::AuthResponse,
        MessageType::PairRequest,
        MessageType::PairResponse,
        MessageType::PairConfirm,
        MessageType::PairComplete,
        MessageType::SessionCreate,
        MessageType::SessionAccept,
        MessageType::SessionClose,
        MessageType::Heartbeat,
        MessageType::HeartbeatResponse,
        MessageType::Text,
        MessageType::VideoRequest,
        MessageType::VideoPacket,
        MessageType::VideoStop,
        MessageType::ScreenInfo,
        MessageType::DesktopConfigure,
        MessageType::DesktopState,
        MessageType::SecurityConfigure,
        MessageType::SecurityState,
        MessageType::HostDevicesConfigure,
        MessageType::HostDevicesState,
        MessageType::InputEvents,
        MessageType::AudioRequest,
        MessageType::MicrophoneConfigure,
        MessageType::MicrophoneState,
        MessageType::Clipboard,
        MessageType::FileOffer,
        MessageType::FileChunk,
        MessageType::FileEnd,
        MessageType::FileResult,
        MessageType::Error,
        MessageType::VirtualDisplayInstall,
        MessageType::VirtualDisplayInstallResult,
        MessageType::HostDisplayConfigure,
        MessageType::HostDisplayState,
    ];

    pub const fn code(self) -> u16 {
        self as u16
    }

    pub const fn name(self) -> &'static str {
        match self {
            MessageType::ClientHello => "ClientHello",
            MessageType::ServerHello => "ServerHello",
            MessageType::AuthRequest => "AuthRequest",
            MessageType::AuthResponse => "AuthResponse",
            MessageType::PairRequest => "PairRequest",
            MessageType::PairResponse => "PairResponse",
            MessageType::PairConfirm => "PairConfirm",
            MessageType::PairComplete => "PairComplete",
            MessageType::SessionCreate => "SessionCreate",
            MessageType::SessionAccept => "SessionAccept",
            MessageType::SessionClose => "SessionClose",
            MessageType::Heartbeat => "Heartbeat",
            MessageType::HeartbeatResponse => "HeartbeatResponse",
            MessageType::Text => "Text",
            MessageType::VideoRequest => "VideoRequest",
            MessageType::VideoPacket => "VideoPacket",
            MessageType::VideoStop => "VideoStop",
            MessageType::ScreenInfo => "ScreenInfo",
            MessageType::DesktopConfigure => "DesktopConfigure",
            MessageType::DesktopState => "DesktopState",
            MessageType::SecurityConfigure => "SecurityConfigure",
            MessageType::SecurityState => "SecurityState",
            MessageType::HostDevicesConfigure => "HostDevicesConfigure",
            MessageType::HostDevicesState => "HostDevicesState",
            MessageType::VirtualDisplayInstall => "VirtualDisplayInstall",
            MessageType::VirtualDisplayInstallResult => "VirtualDisplayInstallResult",
            MessageType::HostDisplayConfigure => "HostDisplayConfigure",
            MessageType::HostDisplayState => "HostDisplayState",
            MessageType::InputEvents => "InputEvents",
            MessageType::AudioRequest => "AudioRequest",
            MessageType::MicrophoneConfigure => "MicrophoneConfigure",
            MessageType::MicrophoneState => "MicrophoneState",
            MessageType::Clipboard => "Clipboard",
            MessageType::FileOffer => "FileOffer",
            MessageType::FileChunk => "FileChunk",
            MessageType::FileEnd => "FileEnd",
            MessageType::FileResult => "FileResult",
            MessageType::Error => "Error",
        }
    }

    /// Largest body (without extension block) accepted for this type.
    pub const fn max_body_len(self) -> u32 {
        match self {
            MessageType::Heartbeat | MessageType::HeartbeatResponse => MAX_SMALL_PAYLOAD,
            MessageType::Text | MessageType::InputEvents => MAX_CONTROL_PAYLOAD,
            MessageType::MicrophoneState
            | MessageType::DesktopState
            | MessageType::HostDisplayState => MAX_CONTROL_PAYLOAD,
            MessageType::VideoPacket => MAX_VIDEO_PAYLOAD,
            MessageType::Clipboard => MAX_CLIPBOARD_PAYLOAD,
            MessageType::FileChunk => MAX_FILE_CHUNK_PAYLOAD,
            _ => MAX_HANDSHAKE_PAYLOAD,
        }
    }
}

impl TryFrom<u16> for MessageType {
    type Error = ProtocolError;

    fn try_from(raw: u16) -> Result<Self, ProtocolError> {
        if let Some(ty) = MessageType::ALL.iter().find(|ty| ty.code() == raw) {
            return Ok(*ty);
        }
        if reserved::is_reserved(raw) {
            return Err(ProtocolError::ReservedMessageType(raw));
        }
        Err(ProtocolError::UnknownMessageType(raw))
    }
}

/// First message on the control stream, sent by the connecting device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHello {
    pub min_version: Version,
    pub max_version: Version,
    /// Must equal the identity proven by the TLS client certificate.
    pub device_id: DeviceId,
    pub device_name: String,
    pub app_version: String,
    pub platform: String,
    pub capabilities: Capabilities,
    /// Fresh random value, mixed into the authentication transcript.
    pub nonce: [u8; TOKEN_LEN],
}

/// Answer to [`ClientHello`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerHello {
    /// Version selected for the rest of the connection.
    pub version: Version,
    /// Must equal the identity proven by the TLS server certificate.
    pub device_id: DeviceId,
    pub device_name: String,
    pub app_version: String,
    pub platform: String,
    pub capabilities: Capabilities,
    pub nonce: [u8; TOKEN_LEN],
    /// Whether the accepting device has the connecting device in its trust
    /// store. Informational: it tells the client whether to authenticate or
    /// to pair, and is never used as an authorization decision.
    pub paired: bool,
    /// Whether a pairing code is currently active on the accepting device.
    pub pairing_available: bool,
}

/// Proof that the connecting device holds the pairing secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthRequest {
    pub proof: [u8; TOKEN_LEN],
}

/// Proof that the accepting device holds the pairing secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthResponse {
    pub proof: [u8; TOKEN_LEN],
    /// Permissions the accepting device grants the connecting device.
    pub granted: Permissions,
}

/// Starts pairing: the connecting device's SPAKE2 message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequest {
    pub spake_message: Vec<u8>,
}

/// The accepting device's SPAKE2 message and its key confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairResponse {
    pub spake_message: Vec<u8>,
    pub confirmation: [u8; TOKEN_LEN],
}

/// The connecting device's key confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairConfirm {
    pub confirmation: [u8; TOKEN_LEN],
}

/// Pairing succeeded and was stored by the accepting device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairComplete {
    /// Permissions the accepting device granted the connecting device.
    pub granted: Permissions,
}

/// What a session is opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionPurpose(pub u8);

impl SessionPurpose {
    /// A long-lived session opened by a user.
    pub const INTERACTIVE: SessionPurpose = SessionPurpose(1);
    /// A short diagnostic session (`tsremote ping`).
    pub const PROBE: SessionPurpose = SessionPurpose(2);

    pub fn name(self) -> &'static str {
        match self.0 {
            1 => "interactive",
            2 => "probe",
            _ => "unknown",
        }
    }
}

/// Identifies a session to continue after a connection loss.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeRequest {
    pub session_id: SessionId,
    pub token: [u8; TOKEN_LEN],
}

/// Requests a new session or the resumption of an existing one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCreate {
    pub purpose: SessionPurpose,
    pub resume: Option<ResumeRequest>,
}

/// The session exists. Its id is carried in the frame header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAccept {
    /// Secret needed to resume the session; rotated on every resume.
    pub resume_token: [u8; TOKEN_LEN],
    /// `true` when an existing session was continued.
    pub resumed: bool,
    pub heartbeat_interval_ms: u32,
    pub heartbeat_timeout_ms: u32,
    /// How long the accepting device keeps the session after a disconnect.
    pub resume_ttl_ms: u32,
    pub permissions: Permissions,
}

/// Ends the session. No further frames follow on the control stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionClose {
    pub reason: CloseReason,
    pub message: String,
}

/// Liveness and round-trip probe. Sent by both peers independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat {
    pub seq: u64,
    /// Sender's monotonic clock in microseconds; opaque to the receiver.
    pub timestamp_micros: u64,
}

/// Echo of a [`Heartbeat`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatResponse {
    pub seq: u64,
    pub echo_timestamp_micros: u64,
}

/// A text message, in either direction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Text {
    /// Per-direction counter starting at 1; survives session resumption.
    pub seq: u64,
    pub text: String,
}

/// Asks the controlled device to share its screen, or changes the
/// parameters of a running stream. Sent on the control stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoRequest {
    /// Index of the display to share (0 = primary).
    pub display: u8,
    /// Pictures wider than this are shrunk by an integer factor.
    /// Zero preserves the original display size; other values must be at least 320.
    pub max_width: u16,
    /// Frame rate limit (1-144). Actual cadence depends on capture and encoding.
    pub fps: u8,
    /// Target bit rate in kbit/s.
    pub bitrate_kbps: u32,
    /// Start with (or insert) a picture that decodes on its own.
    pub keyframe: bool,
}

/// Actual Windows display mode, separate from encoded picture size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DesktopMode {
    pub width: u32,
    pub height: u32,
    /// Zero in a request preserves the current refresh rate when supported.
    pub refresh_hz: u32,
}

impl DesktopMode {
    pub fn is_valid(self) -> bool {
        (320..=16384).contains(&self.width)
            && (200..=16384).contains(&self.height)
            && self.refresh_hz <= 1000
    }
}

/// TSRP 1.1 capability-gated request. Without a mode only power is changed,
/// unless restore_mode explicitly asks to restore the pre-session mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopConfigure {
    pub display: u8,
    pub mode: Option<DesktopMode>,
    #[serde(default)]
    pub restore_mode: bool,
    pub prevent_sleep: bool,
}

/// Actual mode read back after a request, with the display's supported modes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopState {
    pub display: u8,
    pub current: DesktopMode,
    pub supported: Vec<DesktopMode>,
    pub changed: bool,
    pub prevent_sleep: bool,
}

/// Capability-gated security policy scoped to one active screen sharing session.
/// Separate message types keep the existing desktop-mode wire layout stable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityConfigure {
    pub lock_on_end: bool,
}

/// Security policy actually accepted by the controlled desktop agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityState {
    pub lock_on_end: bool,
}

/// TSRP 1.3, capability gated. Omitted fields leave that host setting alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDevicesConfigure {
    pub mute_speakers: Option<bool>,
    pub virtual_display: Option<DesktopMode>,
    pub disable_virtual_display: bool,
}

/// Read-back from the desktop agent; unsupported drivers are reported explicitly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDevicesState {
    pub speakers_muted: bool,
    pub mute_active: bool,
    pub virtual_display: Option<DesktopMode>,
    pub virtual_display_available: bool,
    pub virtual_display_reason: Option<String>,
}

/// TSRP 1.5: explicit display changes; Refresh has no desktop side effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostDisplayAction {
    Refresh,
    AddVirtual,
    RemoveVirtual {
        device: String,
    },
    OnlyVirtual {
        enabled: bool,
    },
    Scale {
        device: String,
        percent: u16,
    },
    /// Offer this exact mode on the virtual display driver, which otherwise
    /// only knows the resolutions written when it was installed.
    EnsureVirtualMode {
        width: u16,
        height: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDisplayConfigure {
    pub action: HostDisplayAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDisplayTarget {
    /// GDI source name for active targets; stable adapter/target ID otherwise.
    pub device: String,
    pub name: String,
    pub active: bool,
    pub is_virtual: bool,
    pub scale_percent: Option<u16>,
    pub index: Option<u8>,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDisplayState {
    pub targets: Vec<HostDisplayTarget>,
    pub only_virtual: bool,
    pub virtual_limit: u8,
}

/// Completion of the pinned virtual display installer on the controlled PC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualDisplayInstallResult {
    pub ok: bool,
    /// User-visible completion or failure detail, bounded by MAX_REASON_BYTES.
    pub reason: String,
}

impl VideoRequest {
    /// Composite of all active monitors, capability-gated by HOST_DISPLAYS.
    pub const ALL_DISPLAYS: u8 = 255;
    pub const MAX_FPS: u8 = 144;
    /// Bounds of the encoder's UINT32 bit/s representation. No product-level
    /// 50 Mbit/s cap is imposed. Both ends must support the requested rate.
    pub const MIN_BITRATE_KBPS: u32 = 200;
    pub const MAX_BITRATE_KBPS: u32 = u32::MAX / 1000;
}

/// One encoded picture, sent on the video stream of the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoPacket {
    /// Visible size of the picture in pixels.
    pub width: u16,
    pub height: u16,
    /// Capture time on the sender's clock, in microseconds.
    pub timestamp_us: u64,
    pub keyframe: bool,
    /// H.264 Annex B byte stream of the picture.
    pub data: Vec<u8>,
}

/// Ends screen sharing. Sent by either side on the control stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoStop {}

/// One display of the sharing device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayDesc {
    /// Size in pixels.
    pub width: u16,
    pub height: u16,
    pub primary: bool,
}

/// What the viewer needs to know about the shared screen besides its
/// pictures. Sent by the sharing device when sharing starts and whenever
/// something in it changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenInfo {
    /// Index (into `displays`) of the display being shared.
    pub display: u8,
    /// The displays that can be asked for with `VideoRequest::display`.
    pub displays: Vec<DisplayDesc>,
    /// Shape of the mouse pointer, see [`crate::input::cursor`].
    pub cursor: u8,
}

/// Keyboard and mouse events for the controlled device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputEvents {
    pub events: Vec<InputEvent>,
}

/// Asks the device whose screen is viewed to send its sound as well, or
/// to stop. The sound arrives as datagrams on the audio channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRequest {
    pub enabled: bool,
}

/// Explicitly routes the controller's microphone to an already installed
/// render endpoint (normally the input of a virtual audio cable).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MicrophoneCommand {
    ListOutputs,
    Start { output_device: String },
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioOutput {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MicrophoneState {
    pub outputs: Vec<AudioOutput>,
    pub active_output: Option<String>,
    pub error: Option<String>,
}

/// Text copied on one device, for the clipboard of the other. Exchanged
/// between a device and the device that views its screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardData {
    pub text: String,
}

/// Whether `name` can be used as a file name on the receiving device as it
/// is: no directory, nothing Windows treats specially.
pub fn is_safe_file_name(name: &str) -> bool {
    if name.is_empty()
        || name.len() > MAX_FILE_NAME_BYTES
        || name.ends_with(['.', ' '])
        || name.starts_with(' ')
        || name
            .chars()
            .any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c))
    {
        return false;
    }
    // Device names are special with any extension ("NUL.txt").
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix)
            .is_some_and(|rest| matches!(rest, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
    };
    !(matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT"))
}

/// Announces a file. First frame on a stream of its own, opened by the
/// sender; followed by [`FileChunk`]s and one [`FileEnd`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOffer {
    /// File name without any directory.
    pub name: String,
    /// Exact size in bytes.
    pub size: u64,
}

/// The next bytes of the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChunk {
    pub data: Vec<u8>,
}

/// All bytes of the file were sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEnd {}

/// The receiver's answer, on the stream of the file: once, at the end or as
/// soon as it gives up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileResult {
    pub ok: bool,
    /// Where the file was saved, or why it was not.
    pub message: String,
}

/// Reports a failure. When `fatal` is set the sender closes the connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorMessage {
    pub code: ErrorCode,
    pub message: String,
    pub fatal: bool,
}

impl ErrorMessage {
    pub fn fatal(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: truncate_reason(message.into()),
            fatal: true,
        }
    }

    pub fn non_fatal(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: truncate_reason(message.into()),
            fatal: false,
        }
    }
}

/// Makes an arbitrary text acceptable as a reason: control characters become
/// spaces and the text is cut at a character boundary below the size limit.
pub fn truncate_reason(text: String) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_REASON_BYTES));
    for ch in text.chars() {
        let ch = if ch.is_control() { ' ' } else { ch };
        if out.len() + ch.len_utf8() > MAX_REASON_BYTES {
            break;
        }
        out.push(ch);
    }
    out
}

/// Any TSRP message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    ClientHello(ClientHello),
    ServerHello(ServerHello),
    AuthRequest(AuthRequest),
    AuthResponse(AuthResponse),
    PairRequest(PairRequest),
    PairResponse(PairResponse),
    PairConfirm(PairConfirm),
    PairComplete(PairComplete),
    SessionCreate(SessionCreate),
    SessionAccept(SessionAccept),
    SessionClose(SessionClose),
    Heartbeat(Heartbeat),
    HeartbeatResponse(HeartbeatResponse),
    Text(Text),
    VideoRequest(VideoRequest),
    VideoPacket(VideoPacket),
    VideoStop(VideoStop),
    ScreenInfo(ScreenInfo),
    DesktopConfigure(DesktopConfigure),
    DesktopState(DesktopState),
    SecurityConfigure(SecurityConfigure),
    SecurityState(SecurityState),
    HostDevicesConfigure(HostDevicesConfigure),
    HostDevicesState(HostDevicesState),
    HostDisplayConfigure(HostDisplayConfigure),
    HostDisplayState(HostDisplayState),
    InputEvents(InputEvents),
    AudioRequest(AudioRequest),
    MicrophoneConfigure(MicrophoneCommand),
    MicrophoneState(MicrophoneState),
    Clipboard(ClipboardData),
    FileOffer(FileOffer),
    FileChunk(FileChunk),
    FileEnd(FileEnd),
    FileResult(FileResult),
    Error(ErrorMessage),
    /// TSRP 1.4; capability-gated request, carrying no paths or executables.
    VirtualDisplayInstall,
    VirtualDisplayInstallResult(VirtualDisplayInstallResult),
}

fn check_len(field: &'static str, len: usize, max: usize) -> Result<(), ProtocolError> {
    if len > max {
        return Err(ProtocolError::FieldTooLong { field, len, max });
    }
    Ok(())
}

/// A short single-line label: bounded, non-empty, no control characters.
fn check_label(
    field: &'static str,
    value: &str,
    max_bytes: usize,
    max_chars: usize,
) -> Result<(), ProtocolError> {
    check_len(field, value.len(), max_bytes)?;
    if value.trim().is_empty() {
        return Err(ProtocolError::InvalidField {
            field,
            reason: "must not be empty",
        });
    }
    if value.chars().count() > max_chars {
        return Err(ProtocolError::FieldTooLong {
            field,
            len: value.chars().count(),
            max: max_chars,
        });
    }
    if value.chars().any(char::is_control) {
        return Err(ProtocolError::InvalidField {
            field,
            reason: "must not contain control characters",
        });
    }
    Ok(())
}

/// A reason text: bounded, may be empty, no control characters.
fn check_reason(field: &'static str, value: &str) -> Result<(), ProtocolError> {
    check_len(field, value.len(), MAX_REASON_BYTES)?;
    if value.chars().any(char::is_control) {
        return Err(ProtocolError::InvalidField {
            field,
            reason: "must not contain control characters",
        });
    }
    Ok(())
}

fn check_spake(field: &'static str, value: &[u8]) -> Result<(), ProtocolError> {
    check_len(field, value.len(), MAX_SPAKE_MESSAGE_BYTES)?;
    if value.is_empty() {
        return Err(ProtocolError::InvalidField {
            field,
            reason: "must not be empty",
        });
    }
    Ok(())
}

fn check_peer_info(
    device_id: &DeviceId,
    device_name: &str,
    app_version: &str,
    platform: &str,
) -> Result<(), ProtocolError> {
    if device_id.is_zero() {
        return Err(ProtocolError::InvalidField {
            field: "device_id",
            reason: "must not be zero",
        });
    }
    check_label(
        "device_name",
        device_name,
        MAX_DEVICE_NAME_BYTES,
        MAX_DEVICE_NAME_CHARS,
    )?;
    check_label(
        "app_version",
        app_version,
        MAX_VERSION_STRING_BYTES,
        MAX_VERSION_STRING_BYTES,
    )?;
    check_label("platform", platform, MAX_PLATFORM_BYTES, MAX_PLATFORM_BYTES)
}

fn encode_body<T: Serialize>(value: &T) -> Result<Vec<u8>, ProtocolError> {
    postcard::to_stdvec(value).map_err(|e| ProtocolError::Encode(e.to_string()))
}

fn decode_body<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, ProtocolError> {
    let (value, rest) = postcard::take_from_bytes::<T>(bytes)
        .map_err(|e| ProtocolError::Malformed(e.to_string()))?;
    if !rest.is_empty() {
        return Err(ProtocolError::TrailingBytes(rest.len()));
    }
    Ok(value)
}

impl Message {
    pub fn message_type(&self) -> MessageType {
        match self {
            Message::ClientHello(_) => MessageType::ClientHello,
            Message::ServerHello(_) => MessageType::ServerHello,
            Message::AuthRequest(_) => MessageType::AuthRequest,
            Message::AuthResponse(_) => MessageType::AuthResponse,
            Message::PairRequest(_) => MessageType::PairRequest,
            Message::PairResponse(_) => MessageType::PairResponse,
            Message::PairConfirm(_) => MessageType::PairConfirm,
            Message::PairComplete(_) => MessageType::PairComplete,
            Message::SessionCreate(_) => MessageType::SessionCreate,
            Message::SessionAccept(_) => MessageType::SessionAccept,
            Message::SessionClose(_) => MessageType::SessionClose,
            Message::Heartbeat(_) => MessageType::Heartbeat,
            Message::HeartbeatResponse(_) => MessageType::HeartbeatResponse,
            Message::Text(_) => MessageType::Text,
            Message::VideoRequest(_) => MessageType::VideoRequest,
            Message::VideoPacket(_) => MessageType::VideoPacket,
            Message::VideoStop(_) => MessageType::VideoStop,
            Message::ScreenInfo(_) => MessageType::ScreenInfo,
            Message::DesktopConfigure(_) => MessageType::DesktopConfigure,
            Message::DesktopState(_) => MessageType::DesktopState,
            Message::SecurityConfigure(_) => MessageType::SecurityConfigure,
            Message::SecurityState(_) => MessageType::SecurityState,
            Message::HostDevicesConfigure(_) => MessageType::HostDevicesConfigure,
            Message::HostDevicesState(_) => MessageType::HostDevicesState,
            Message::HostDisplayConfigure(_) => MessageType::HostDisplayConfigure,
            Message::HostDisplayState(_) => MessageType::HostDisplayState,
            Message::VirtualDisplayInstall => MessageType::VirtualDisplayInstall,
            Message::VirtualDisplayInstallResult(_) => MessageType::VirtualDisplayInstallResult,
            Message::InputEvents(_) => MessageType::InputEvents,
            Message::AudioRequest(_) => MessageType::AudioRequest,
            Message::MicrophoneConfigure(_) => MessageType::MicrophoneConfigure,
            Message::MicrophoneState(_) => MessageType::MicrophoneState,
            Message::Clipboard(_) => MessageType::Clipboard,
            Message::FileOffer(_) => MessageType::FileOffer,
            Message::FileChunk(_) => MessageType::FileChunk,
            Message::FileEnd(_) => MessageType::FileEnd,
            Message::FileResult(_) => MessageType::FileResult,
            Message::Error(_) => MessageType::Error,
        }
    }

    /// Name of the message type, for logs.
    pub fn name(&self) -> &'static str {
        self.message_type().name()
    }

    /// Checks every field against the protocol limits. Applied to outgoing
    /// messages before encoding and to incoming messages after decoding.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Message::ClientHello(m) => {
                if m.min_version > m.max_version {
                    return Err(ProtocolError::InvalidField {
                        field: "min_version",
                        reason: "must not exceed max_version",
                    });
                }
                check_peer_info(&m.device_id, &m.device_name, &m.app_version, &m.platform)
            }
            Message::ServerHello(m) => {
                check_peer_info(&m.device_id, &m.device_name, &m.app_version, &m.platform)
            }
            Message::PairRequest(m) => check_spake("spake_message", &m.spake_message),
            Message::PairResponse(m) => check_spake("spake_message", &m.spake_message),
            Message::SessionCreate(m) => match &m.resume {
                Some(resume) if resume.session_id.is_zero() => Err(ProtocolError::InvalidField {
                    field: "resume.session_id",
                    reason: "must not be zero",
                }),
                _ => Ok(()),
            },
            Message::SessionAccept(m) => {
                if m.heartbeat_interval_ms == 0 || m.heartbeat_timeout_ms <= m.heartbeat_interval_ms
                {
                    return Err(ProtocolError::InvalidField {
                        field: "heartbeat_timeout_ms",
                        reason: "must be larger than a non-zero heartbeat_interval_ms",
                    });
                }
                Ok(())
            }
            Message::SessionClose(m) => check_reason("message", &m.message),
            Message::Text(m) => {
                check_len("text", m.text.len(), MAX_TEXT_BYTES)?;
                if m.seq == 0 {
                    return Err(ProtocolError::InvalidField {
                        field: "seq",
                        reason: "must start at 1",
                    });
                }
                Ok(())
            }
            Message::Error(m) => check_reason("message", &m.message),
            Message::VideoRequest(m) => {
                if m.fps == 0 || m.fps > VideoRequest::MAX_FPS {
                    return Err(ProtocolError::InvalidField {
                        field: "fps",
                        reason: "must be between 1 and 144",
                    });
                }
                if (m.max_width != 0 && m.max_width < 320)
                    || m.bitrate_kbps < 100
                    || m.bitrate_kbps > VideoRequest::MAX_BITRATE_KBPS
                {
                    return Err(ProtocolError::InvalidField {
                        field: "max_width / bitrate_kbps",
                        reason: "out of range",
                    });
                }
                Ok(())
            }
            Message::VideoPacket(m) => {
                check_len("data", m.data.len(), MAX_VIDEO_DATA)?;
                if m.data.is_empty() || m.width < 16 || m.height < 16 {
                    return Err(ProtocolError::InvalidField {
                        field: "width / height / data",
                        reason: "empty picture",
                    });
                }
                Ok(())
            }
            Message::Clipboard(m) => {
                check_len("text", m.text.len(), MAX_CLIPBOARD_BYTES)?;
                if m.text.is_empty() || m.text.contains('\0') {
                    return Err(ProtocolError::InvalidField {
                        field: "text",
                        reason: "empty, or contains a NUL character",
                    });
                }
                Ok(())
            }
            Message::MicrophoneConfigure(command) => {
                if let MicrophoneCommand::Start { output_device } = command {
                    check_len("output device", output_device.len(), 1024)?;
                    if output_device.is_empty() || output_device.contains('\0') {
                        return Err(ProtocolError::InvalidField {
                            field: "output device",
                            reason: "empty or contains NUL",
                        });
                    }
                }
                Ok(())
            }
            Message::MicrophoneState(state) => {
                check_len("audio outputs", state.outputs.len(), 16)?;
                for output in &state.outputs {
                    check_len("output id", output.id.len(), 1024)?;
                    check_len("output name", output.name.len(), 1536)?;
                }
                if let Some(id) = &state.active_output {
                    check_len("active output", id.len(), 1024)?;
                }
                if let Some(error) = &state.error {
                    check_reason("microphone error", error)?;
                }
                Ok(())
            }
            Message::FileOffer(m) => {
                if !is_safe_file_name(&m.name) {
                    return Err(ProtocolError::InvalidField {
                        field: "name",
                        reason: "not usable as a file name",
                    });
                }
                Ok(())
            }
            Message::FileChunk(m) => {
                check_len("data", m.data.len(), MAX_FILE_CHUNK)?;
                if m.data.is_empty() {
                    return Err(ProtocolError::InvalidField {
                        field: "data",
                        reason: "empty",
                    });
                }
                Ok(())
            }
            Message::FileResult(m) => check_reason("message", &m.message),
            Message::ScreenInfo(m) => check_len("displays", m.displays.len(), MAX_DISPLAYS),
            Message::DesktopConfigure(m) => {
                if m.mode.is_some_and(|mode| !mode.is_valid())
                    || (m.restore_mode && m.mode.is_some())
                {
                    return Err(ProtocolError::InvalidField {
                        field: "desktop mode",
                        reason: "out of range",
                    });
                }
                Ok(())
            }
            Message::DesktopState(m) => {
                check_len(
                    "display modes",
                    m.supported.len(),
                    crate::limits::MAX_DESKTOP_MODES,
                )?;
                if !m.current.is_valid() || m.supported.iter().any(|mode| !mode.is_valid()) {
                    return Err(ProtocolError::InvalidField {
                        field: "desktop mode",
                        reason: "out of range",
                    });
                }
                Ok(())
            }
            Message::InputEvents(m) => {
                check_len("events", m.events.len(), MAX_EVENTS)?;
                if m.events.is_empty() || !m.events.iter().all(InputEvent::is_valid) {
                    return Err(ProtocolError::InvalidField {
                        field: "events",
                        reason: "empty or malformed input event",
                    });
                }
                Ok(())
            }
            Message::HostDevicesConfigure(m) => {
                if m.virtual_display.is_some_and(|mode| !mode.is_valid())
                    || (m.disable_virtual_display && m.virtual_display.is_some())
                {
                    return Err(ProtocolError::InvalidField {
                        field: "virtual display",
                        reason: "invalid or conflicting mode",
                    });
                }
                Ok(())
            }
            Message::HostDisplayConfigure(m) => {
                let device = match &m.action {
                    HostDisplayAction::RemoveVirtual { device }
                    | HostDisplayAction::Scale { device, .. } => Some(device),
                    _ => None,
                };
                if device.is_some_and(|value| {
                    value.is_empty() || value.len() > 128 || value.contains('\0')
                }) || matches!(m.action, HostDisplayAction::Scale { percent, .. } if !(100..=500).contains(&percent))
                {
                    return Err(ProtocolError::InvalidField {
                        field: "host display",
                        reason: "invalid request",
                    });
                }
                Ok(())
            }
            Message::HostDisplayState(m) => {
                if m.targets.len() > MAX_DISPLAYS
                    || m.virtual_limit > 16
                    || m.targets.iter().any(|target| {
                        target.device.len() > 128
                            || target.name.len() > 512
                            || target.device.contains('\0')
                            || target.width > 65536
                            || target.height > 65536
                            || target
                                .scale_percent
                                .is_some_and(|percent| !(100..=500).contains(&percent))
                    })
                {
                    return Err(ProtocolError::InvalidField {
                        field: "host display",
                        reason: "invalid state",
                    });
                }
                Ok(())
            }
            Message::HostDevicesState(m) => {
                if m.virtual_display.is_some_and(|mode| !mode.is_valid()) {
                    return Err(ProtocolError::InvalidField {
                        field: "virtual display",
                        reason: "out of range",
                    });
                }
                if let Some(reason) = &m.virtual_display_reason {
                    check_reason("virtual display reason", reason)?;
                }
                Ok(())
            }
            Message::VirtualDisplayInstallResult(result) => {
                check_reason("virtual display install result", &result.reason)
            }
            Message::VirtualDisplayInstall
            | Message::AuthRequest(_)
            | Message::AuthResponse(_)
            | Message::PairConfirm(_)
            | Message::PairComplete(_)
            | Message::VideoStop(_)
            | Message::AudioRequest(_)
            | Message::SecurityConfigure(_)
            | Message::SecurityState(_)
            | Message::FileEnd(_)
            | Message::Heartbeat(_)
            | Message::HeartbeatResponse(_) => Ok(()),
        }
    }

    /// Serialises the body (without header) after validating it.
    pub fn encode_body(&self) -> Result<Vec<u8>, ProtocolError> {
        self.validate()?;
        let body = match self {
            Message::ClientHello(m) => encode_body(m),
            Message::ServerHello(m) => encode_body(m),
            Message::AuthRequest(m) => encode_body(m),
            Message::AuthResponse(m) => encode_body(m),
            Message::PairRequest(m) => encode_body(m),
            Message::PairResponse(m) => encode_body(m),
            Message::PairConfirm(m) => encode_body(m),
            Message::PairComplete(m) => encode_body(m),
            Message::SessionCreate(m) => encode_body(m),
            Message::SessionAccept(m) => encode_body(m),
            Message::SessionClose(m) => encode_body(m),
            Message::Heartbeat(m) => encode_body(m),
            Message::HeartbeatResponse(m) => encode_body(m),
            Message::Text(m) => encode_body(m),
            Message::VideoRequest(m) => encode_body(m),
            Message::VideoPacket(m) => encode_body(m),
            Message::VideoStop(m) => encode_body(m),
            Message::ScreenInfo(m) => encode_body(m),
            Message::DesktopConfigure(m) => encode_body(m),
            Message::DesktopState(m) => encode_body(m),
            Message::SecurityConfigure(m) => encode_body(m),
            Message::SecurityState(m) => encode_body(m),
            Message::HostDevicesConfigure(m) => encode_body(m),
            Message::HostDevicesState(m) => encode_body(m),
            Message::HostDisplayConfigure(m) => encode_body(m),
            Message::HostDisplayState(m) => encode_body(m),
            Message::VirtualDisplayInstall => encode_body(&()),
            Message::VirtualDisplayInstallResult(m) => encode_body(m),
            Message::InputEvents(m) => encode_body(m),
            Message::AudioRequest(m) => encode_body(m),
            Message::MicrophoneConfigure(m) => encode_body(m),
            Message::MicrophoneState(m) => encode_body(m),
            Message::Clipboard(m) => encode_body(m),
            Message::FileOffer(m) => encode_body(m),
            Message::FileChunk(m) => encode_body(m),
            Message::FileEnd(m) => encode_body(m),
            Message::FileResult(m) => encode_body(m),
            Message::Error(m) => encode_body(m),
        }?;
        let max = self.message_type().max_body_len();
        if body.len() as u64 > u64::from(max) {
            return Err(ProtocolError::PayloadTooLarge {
                len: body.len() as u64,
                max: max.into(),
            });
        }
        Ok(body)
    }

    /// Parses and validates a body of the given type.
    pub fn decode_body(ty: MessageType, body: &[u8]) -> Result<Self, ProtocolError> {
        let max = ty.max_body_len();
        if body.len() as u64 > u64::from(max) {
            return Err(ProtocolError::PayloadTooLarge {
                len: body.len() as u64,
                max: max.into(),
            });
        }
        let message = match ty {
            MessageType::ClientHello => Message::ClientHello(decode_body(body)?),
            MessageType::ServerHello => Message::ServerHello(decode_body(body)?),
            MessageType::AuthRequest => Message::AuthRequest(decode_body(body)?),
            MessageType::AuthResponse => Message::AuthResponse(decode_body(body)?),
            MessageType::PairRequest => Message::PairRequest(decode_body(body)?),
            MessageType::PairResponse => Message::PairResponse(decode_body(body)?),
            MessageType::PairConfirm => Message::PairConfirm(decode_body(body)?),
            MessageType::PairComplete => Message::PairComplete(decode_body(body)?),
            MessageType::SessionCreate => Message::SessionCreate(decode_body(body)?),
            MessageType::SessionAccept => Message::SessionAccept(decode_body(body)?),
            MessageType::SessionClose => Message::SessionClose(decode_body(body)?),
            MessageType::Heartbeat => Message::Heartbeat(decode_body(body)?),
            MessageType::HeartbeatResponse => Message::HeartbeatResponse(decode_body(body)?),
            MessageType::Text => Message::Text(decode_body(body)?),
            MessageType::VideoRequest => Message::VideoRequest(decode_body(body)?),
            MessageType::VideoPacket => Message::VideoPacket(decode_body(body)?),
            MessageType::VideoStop => Message::VideoStop(decode_body(body)?),
            MessageType::ScreenInfo => Message::ScreenInfo(decode_body(body)?),
            MessageType::DesktopConfigure => Message::DesktopConfigure(decode_body(body)?),
            MessageType::DesktopState => Message::DesktopState(decode_body(body)?),
            MessageType::SecurityConfigure => Message::SecurityConfigure(decode_body(body)?),
            MessageType::SecurityState => Message::SecurityState(decode_body(body)?),
            MessageType::HostDevicesConfigure => Message::HostDevicesConfigure(decode_body(body)?),
            MessageType::HostDevicesState => Message::HostDevicesState(decode_body(body)?),
            MessageType::HostDisplayConfigure => Message::HostDisplayConfigure(decode_body(body)?),
            MessageType::HostDisplayState => Message::HostDisplayState(decode_body(body)?),
            MessageType::VirtualDisplayInstall => {
                let () = decode_body(body)?;
                Message::VirtualDisplayInstall
            }
            MessageType::VirtualDisplayInstallResult => {
                Message::VirtualDisplayInstallResult(decode_body(body)?)
            }
            MessageType::InputEvents => Message::InputEvents(decode_body(body)?),
            MessageType::AudioRequest => Message::AudioRequest(decode_body(body)?),
            MessageType::MicrophoneConfigure => Message::MicrophoneConfigure(decode_body(body)?),
            MessageType::MicrophoneState => Message::MicrophoneState(decode_body(body)?),
            MessageType::Clipboard => Message::Clipboard(decode_body(body)?),
            MessageType::FileOffer => Message::FileOffer(decode_body(body)?),
            MessageType::FileChunk => Message::FileChunk(decode_body(body)?),
            MessageType::FileEnd => Message::FileEnd(decode_body(body)?),
            MessageType::FileResult => Message::FileResult(decode_body(body)?),
            MessageType::Error => Message::Error(decode_body(body)?),
        };
        message.validate()?;
        Ok(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_driver_install_messages_have_bounded_stable_new_types() {
        assert_eq!(MessageType::VirtualDisplayInstall.code(), 0x010A);
        assert_eq!(MessageType::VirtualDisplayInstallResult.code(), 0x010B);
        assert_eq!(MessageType::HostDevicesState.code(), 0x0109);
        for message in [
            Message::VirtualDisplayInstall,
            Message::VirtualDisplayInstallResult(VirtualDisplayInstallResult {
                ok: true,
                reason: "被控端驱动安装完成".into(),
            }),
            Message::VirtualDisplayInstallResult(VirtualDisplayInstallResult {
                ok: false,
                reason: "需要被控端管理员批准".into(),
            }),
        ] {
            let bytes = message.encode_body().unwrap();
            assert_eq!(
                Message::decode_body(message.message_type(), &bytes).unwrap(),
                message
            );
        }
        assert_eq!(Message::VirtualDisplayInstall.encode_body().unwrap(), []);
        assert!(Message::decode_body(MessageType::VirtualDisplayInstall, &[1]).is_err());
        let oversized = VirtualDisplayInstallResult {
            ok: false,
            reason: "x".repeat(MAX_REASON_BYTES + 1),
        };
        assert!(
            Message::VirtualDisplayInstallResult(oversized.clone())
                .encode_body()
                .is_err()
        );
        let bytes = encode_body(&oversized).unwrap();
        assert!(Message::decode_body(MessageType::VirtualDisplayInstallResult, &bytes).is_err());
    }

    fn video_request(max_width: u16) -> VideoRequest {
        VideoRequest {
            display: 0,
            max_width,
            fps: 30,
            bitrate_kbps: 20_000,
            keyframe: true,
        }
    }

    #[test]
    fn video_request_original_size_and_supported_widths_round_trip() {
        for width in [0, 320, 1280, 1920, 2560, u16::MAX] {
            let message = Message::VideoRequest(video_request(width));
            let body = message.encode_body().unwrap();
            assert_eq!(
                Message::decode_body(MessageType::VideoRequest, &body).unwrap(),
                message,
                "max_width={width}"
            );
        }
    }

    #[test]
    fn video_bitrate_has_no_fifty_megabit_product_cap() {
        for bitrate_kbps in [50_001, 100_001, 500_000, VideoRequest::MAX_BITRATE_KBPS] {
            let message = Message::VideoRequest(VideoRequest {
                bitrate_kbps,
                ..video_request(0)
            });
            let body = message.encode_body().unwrap();
            assert_eq!(
                Message::decode_body(MessageType::VideoRequest, &body).unwrap(),
                message
            );
        }
    }

    #[test]
    fn video_request_nonzero_widths_below_minimum_are_refused_in_both_directions() {
        for width in 1..320 {
            let request = video_request(width);
            assert!(Message::VideoRequest(request).encode_body().is_err());
            // Simulate an untrusted peer that serializes without validation.
            let body = encode_body(&request).unwrap();
            assert!(Message::decode_body(MessageType::VideoRequest, &body).is_err());
        }
    }

    #[test]
    fn video_request_all_viewer_frame_rates_round_trip() {
        for fps in [30, 60, 90, 144] {
            let message = Message::VideoRequest(VideoRequest {
                fps,
                ..video_request(0)
            });
            let body = message.encode_body().unwrap();
            assert_eq!(
                Message::decode_body(MessageType::VideoRequest, &body).unwrap(),
                message
            );
        }
    }

    #[test]
    fn video_request_original_size_still_checks_frame_rate_and_bitrate_limits() {
        for (fps, bitrate_kbps) in [(0, 20_000), (145, 20_000), (30, 99), (30, u32::MAX)] {
            let request = VideoRequest {
                fps,
                bitrate_kbps,
                ..video_request(0)
            };
            assert!(Message::VideoRequest(request).encode_body().is_err());
            let body = encode_body(&request).unwrap();
            assert!(Message::decode_body(MessageType::VideoRequest, &body).is_err());
        }
    }

    #[test]
    fn file_names_that_could_leave_the_download_folder_are_refused() {
        for good in [
            "a.txt",
            "报告 2026.pdf",
            "archive.tar.gz",
            ".gitignore",
            "no extension",
            "console.log",
            "com10.txt",
        ] {
            assert!(is_safe_file_name(good), "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            "..\\x",
            "C:x",
            "a:b",
            "x?",
            "x*",
            "a|b",
            "<a>",
            "a\"b",
            "trailing.",
            "trailing ",
            " leading",
            "nul",
            "NUL.txt",
            "con",
            "Com1",
            "lpt9.doc",
            "aux.h",
            "prn",
            "a\nb",
            "a\0b",
        ] {
            assert!(!is_safe_file_name(bad), "{bad:?}");
        }
        assert!(is_safe_file_name(&"x".repeat(255)));
        assert!(!is_safe_file_name(&"x".repeat(256)));
    }

    #[test]
    fn type_codes_are_unique_and_resolve() {
        let mut seen = std::collections::HashSet::new();
        for ty in MessageType::ALL {
            assert!(seen.insert(ty.code()), "duplicate code {:#06x}", ty.code());
            assert_eq!(MessageType::try_from(ty.code()).unwrap(), ty);
            assert!(!reserved::is_reserved(ty.code()));
        }
    }

    #[test]
    fn desktop_power_only_and_restore_are_distinct_validated_requests() {
        let mode = DesktopMode {
            width: 1920,
            height: 1080,
            refresh_hz: 0,
        };
        for (mode, restore_mode) in [(None, false), (None, true), (Some(mode), false)] {
            let message = Message::DesktopConfigure(DesktopConfigure {
                display: 0,
                mode,
                restore_mode,
                prevent_sleep: true,
            });
            let encoded = message.encode_body().unwrap();
            assert_eq!(
                Message::decode_body(MessageType::DesktopConfigure, &encoded).unwrap(),
                message
            );
        }
        assert!(
            Message::DesktopConfigure(DesktopConfigure {
                display: 0,
                mode: Some(mode),
                restore_mode: true,
                prevent_sleep: false
            })
            .validate()
            .is_err()
        );
        assert!(
            Message::DesktopConfigure(DesktopConfigure {
                display: 0,
                mode: Some(DesktopMode { width: 0, ..mode }),
                restore_mode: false,
                prevent_sleep: false
            })
            .validate()
            .is_err()
        );
    }

    #[test]
    fn reserved_and_unknown_types_are_distinguished() {
        for (code, _) in reserved::ALL {
            assert_eq!(
                MessageType::try_from(code),
                Err(ProtocolError::ReservedMessageType(code))
            );
        }
        assert_eq!(
            MessageType::try_from(0x7777),
            Err(ProtocolError::UnknownMessageType(0x7777))
        );
        assert_eq!(
            MessageType::try_from(0),
            Err(ProtocolError::UnknownMessageType(0))
        );
    }

    #[test]
    fn host_devices_have_bounded_modes_and_independent_mute_requests() {
        let request = HostDevicesConfigure {
            mute_speakers: Some(true),
            virtual_display: None,
            disable_virtual_display: false,
        };
        let message = Message::HostDevicesConfigure(request.clone());
        assert_eq!(message.encode_body().unwrap(), [1, 1, 0, 0]);
        let malformed = Message::HostDevicesConfigure(HostDevicesConfigure {
            virtual_display: Some(DesktopMode {
                width: 0,
                height: 1080,
                refresh_hz: 60,
            }),
            ..request.clone()
        });
        assert!(malformed.validate().is_err());
        let conflicting = Message::HostDevicesConfigure(HostDevicesConfigure {
            virtual_display: Some(DesktopMode {
                width: 1920,
                height: 1080,
                refresh_hz: 60,
            }),
            disable_virtual_display: true,
            ..request
        });
        assert!(conflicting.validate().is_err());
        let oversized = Message::HostDevicesState(HostDevicesState {
            speakers_muted: false,
            mute_active: false,
            virtual_display: None,
            virtual_display_available: false,
            virtual_display_reason: Some("x".repeat(MAX_REASON_BYTES + 1)),
        });
        assert!(oversized.validate().is_err());
    }

    #[test]
    fn microphone_routing_requires_a_bounded_explicit_endpoint() {
        for output_device in [String::new(), "id\0tail".into(), "x".repeat(1025)] {
            assert!(
                Message::MicrophoneConfigure(MicrophoneCommand::Start { output_device })
                    .encode_body()
                    .is_err()
            );
        }
        for command in [
            MicrophoneCommand::ListOutputs,
            MicrophoneCommand::Stop,
            MicrophoneCommand::Start {
                output_device: "existing-output".into(),
            },
        ] {
            let message = Message::MicrophoneConfigure(command);
            assert_eq!(
                Message::decode_body(
                    MessageType::MicrophoneConfigure,
                    &message.encode_body().unwrap()
                )
                .unwrap(),
                message
            );
        }
        let too_many = MicrophoneState {
            outputs: vec![
                AudioOutput {
                    id: "id".into(),
                    name: "name".into()
                };
                17
            ],
            ..Default::default()
        };
        assert!(Message::MicrophoneState(too_many).encode_body().is_err());
    }

    #[test]
    fn reason_truncation_respects_char_boundaries() {
        let long = "é".repeat(MAX_REASON_BYTES);
        let cut = truncate_reason(long);
        assert!(cut.len() <= MAX_REASON_BYTES);
        assert!(cut.chars().all(|c| c == 'é'));
        assert_eq!(truncate_reason("a\nb\u{0}c".into()), "a b c");
    }

    #[test]
    fn error_constructors_produce_valid_messages() {
        let msg = Message::Error(ErrorMessage::fatal(
            ErrorCode::INTERNAL,
            "x\r\n".repeat(1000),
        ));
        msg.validate().unwrap();
        msg.encode_body().unwrap();
    }
}
