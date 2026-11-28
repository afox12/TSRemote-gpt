//! Hard limits applied to everything received from the network.
//!
//! The limits are deliberately small for V0.1: only control traffic exists.
//! Bulk data (video, audio, files) will use their own channels with their own
//! limits and must not raise these.

/// Absolute upper bound of a stream frame payload, for any channel.
///
/// Video frames can legitimately be several megabytes at high resolution and
/// bitrate.  Keeping this at 1 MiB caused the encoder's oversize-frame
/// fallback to repeatedly halve the requested bitrate, so a setting such as
/// 100 MB/s settled around 5--6 MB/s in practice.
pub const MAX_FRAME_PAYLOAD: u32 = 8 * 1024 * 1024 + 64;

/// Upper bound of a payload on the control stream.
pub const MAX_CONTROL_PAYLOAD: u32 = 64 * 1024;

/// Upper bound for handshake messages (hello, auth, pairing, session setup).
pub const MAX_HANDSHAKE_PAYLOAD: u32 = 4 * 1024;

/// Upper bound for fixed-size control messages such as heartbeats.
pub const MAX_SMALL_PAYLOAD: u32 = 256;

/// Maximum UTF-8 length of a text message.
pub const MAX_TEXT_BYTES: usize = 16 * 1024;

/// Maximum length of a device name in bytes and in characters.
pub const MAX_DEVICE_NAME_BYTES: usize = 256;
pub const MAX_DEVICE_NAME_CHARS: usize = 64;

/// Maximum length of a version string (`"0.1.0"`).
pub const MAX_VERSION_STRING_BYTES: usize = 64;

/// Maximum length of a platform string (`"windows"`).
pub const MAX_PLATFORM_BYTES: usize = 32;

/// Maximum length of a human readable reason or error text.
pub const MAX_REASON_BYTES: usize = 512;

/// Maximum length of a SPAKE2 protocol message.
pub const MAX_SPAKE_MESSAGE_BYTES: usize = 64;

/// Maximum size of the extension block, excluding its two length bytes.
pub const MAX_EXTENSION_BLOCK: usize = 4 * 1024;

/// Maximum number of extensions in one frame.
pub const MAX_EXTENSIONS: usize = 16;

/// Maximum size of a single extension value.
pub const MAX_EXTENSION_DATA: usize = 1024;

/// Maximum payload of a TSRP datagram (after the 8 byte datagram header).
///
/// Tailscale's tunnel MTU is 1280 bytes; QUIC over it leaves a little under
/// 1200 bytes for an unreliable datagram.
pub const MAX_DATAGRAM_PAYLOAD: usize = 1100;

/// Largest encoded picture carried in one `VideoPacket`.
pub const MAX_VIDEO_DATA: usize = 8 * 1024 * 1024;

/// Upper bound of a `VideoPacket` body (picture plus a small header).
pub const MAX_VIDEO_PAYLOAD: u32 = MAX_VIDEO_DATA as u32 + 64;

/// Longest clipboard text that is synchronised, in bytes of UTF-8.
pub const MAX_CLIPBOARD_BYTES: usize = 256 * 1024;

/// Upper bound of a `Clipboard` body.
pub const MAX_CLIPBOARD_PAYLOAD: u32 = MAX_CLIPBOARD_BYTES as u32 + 16;

/// Longest file name accepted in a `FileOffer`, in bytes of UTF-8.
pub const MAX_FILE_NAME_BYTES: usize = 255;

/// Largest piece of a file carried in one `FileChunk`.
pub const MAX_FILE_CHUNK: usize = 256 * 1024;

/// Upper bound of a `FileChunk` body.
pub const MAX_FILE_CHUNK_PAYLOAD: u32 = MAX_FILE_CHUNK as u32 + 16;

/// Most displays listed in a `ScreenInfo`.
pub const MAX_DISPLAYS: usize = 16;

/// All modes returned by the bounded Windows enumeration (TSRP 1.2).
pub const MAX_DESKTOP_MODES: usize = 4096;
