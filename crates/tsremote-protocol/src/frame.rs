//! Complete stream frames: header, optional extension block, message body.

use tsremote_core::SessionId;

use crate::error::ProtocolError;
use crate::extension::{self, Extension};
use crate::header::{FrameFlags, FrameHeader, HEADER_LEN};
use crate::limits::{MAX_EXTENSION_BLOCK, MAX_FRAME_PAYLOAD};
use crate::message::{Message, MessageType};
use crate::version::Version;

/// A decoded frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub header: FrameHeader,
    pub extensions: Vec<Extension>,
    pub message: Message,
}

impl Frame {
    pub fn session_id(&self) -> SessionId {
        self.header.session_id
    }
}

/// Largest payload acceptable for the frame described by `header`.
///
/// Resolves the message type first, so unknown and reserved types are
/// rejected before a single payload byte is read. Call this after decoding
/// the header and before allocating the payload buffer.
pub fn max_payload_len(header: &FrameHeader) -> Result<u32, ProtocolError> {
    let ty = MessageType::try_from(header.message_type)?;
    let mut max = ty.max_body_len();
    if header.flags.contains(FrameFlags::EXTENSIONS) {
        max += 2 + MAX_EXTENSION_BLOCK as u32;
    }
    Ok(max.min(MAX_FRAME_PAYLOAD))
}

/// Validates the announced payload length of `header` against the limit of
/// its message type.
pub fn check_header(header: &FrameHeader) -> Result<(), ProtocolError> {
    header.check_payload_len(max_payload_len(header)?)
}

/// Encodes `message` as a frame of the current protocol version without
/// extensions.
pub fn encode_frame(session_id: SessionId, message: &Message) -> Result<Vec<u8>, ProtocolError> {
    encode_frame_with(Version::CURRENT, session_id, message, &[])
}

/// Encodes `message` with an explicit version and extensions.
pub fn encode_frame_with(
    version: Version,
    session_id: SessionId,
    message: &Message,
    extensions: &[Extension],
) -> Result<Vec<u8>, ProtocolError> {
    let body = message.encode_body()?;
    let mut out = Vec::with_capacity(HEADER_LEN + body.len() + 16);
    out.extend_from_slice(&[0u8; HEADER_LEN]);
    let flags = if extensions.is_empty() {
        FrameFlags::NONE
    } else {
        extension::encode_block(extensions, &mut out)?;
        FrameFlags::EXTENSIONS
    };
    out.extend_from_slice(&body);

    let payload_len = out.len() - HEADER_LEN;
    let header = FrameHeader {
        version,
        message_type: message.message_type().code(),
        flags,
        session_id,
        payload_len: payload_len as u32,
    };
    check_header(&header)?;
    out[..HEADER_LEN].copy_from_slice(&header.encode());
    Ok(out)
}

/// Decodes the payload that belongs to an already decoded `header`.
///
/// `payload` must be exactly `header.payload_len` bytes.
pub fn decode_payload(header: &FrameHeader, payload: &[u8]) -> Result<Frame, ProtocolError> {
    check_header(header)?;
    if payload.len() != header.payload_len as usize {
        return Err(ProtocolError::Truncated {
            needed: header.payload_len as usize,
            available: payload.len(),
        });
    }
    let ty = MessageType::try_from(header.message_type)?;
    let (extensions, used) = if header.flags.contains(FrameFlags::EXTENSIONS) {
        extension::decode_block(payload)?
    } else {
        (Vec::new(), 0)
    };
    let message = Message::decode_body(ty, &payload[used..])?;
    Ok(Frame {
        header: *header,
        extensions,
        message,
    })
}

/// Decodes one frame from the start of `bytes`.
///
/// Returns the frame and the number of bytes it occupied.
pub fn decode_frame(bytes: &[u8]) -> Result<(Frame, usize), ProtocolError> {
    let header = FrameHeader::decode_slice(bytes)?;
    check_header(&header)?;
    let total = HEADER_LEN + header.payload_len as usize;
    let payload = bytes
        .get(HEADER_LEN..total)
        .ok_or(ProtocolError::Truncated {
            needed: total,
            available: bytes.len(),
        })?;
    Ok((decode_payload(&header, payload)?, total))
}

#[cfg(test)]
mod tests {
    use tsremote_core::DeviceId;

    use super::*;
    use crate::limits::{MAX_SMALL_PAYLOAD, MAX_TEXT_BYTES};
    use crate::message::*;
    use crate::types::{Capabilities, CloseReason, ErrorCode, Permissions};

    fn client_hello() -> ClientHello {
        ClientHello {
            min_version: Version::MIN_SUPPORTED,
            max_version: Version::CURRENT,
            device_id: DeviceId::from_bytes([0x11; 32]),
            device_name: "办公室-PC".into(),
            app_version: "0.1.0".into(),
            platform: "windows".into(),
            capabilities: Capabilities::current(),
            nonce: [0x22; 32],
        }
    }

    fn server_hello() -> ServerHello {
        ServerHello {
            version: Version::CURRENT,
            device_id: DeviceId::from_bytes([0x33; 32]),
            device_name: "home".into(),
            app_version: "0.1.0".into(),
            platform: "windows".into(),
            capabilities: Capabilities::current(),
            nonce: [0x44; 32],
            paired: true,
            pairing_available: false,
        }
    }

    /// One valid instance of every implemented message.
    pub(crate) fn samples() -> Vec<Message> {
        vec![
            Message::ClientHello(client_hello()),
            Message::ServerHello(server_hello()),
            Message::AuthRequest(AuthRequest { proof: [1; 32] }),
            Message::AuthResponse(AuthResponse {
                proof: [2; 32],
                granted: Permissions::INCOMING_SESSION,
            }),
            Message::PairRequest(PairRequest {
                spake_message: vec![3; 33],
            }),
            Message::PairResponse(PairResponse {
                spake_message: vec![4; 33],
                confirmation: [5; 32],
            }),
            Message::PairConfirm(PairConfirm {
                confirmation: [6; 32],
            }),
            Message::PairComplete(PairComplete {
                granted: Permissions::INCOMING_SESSION,
            }),
            Message::SessionCreate(SessionCreate {
                purpose: SessionPurpose::INTERACTIVE,
                resume: None,
            }),
            Message::SessionCreate(SessionCreate {
                purpose: SessionPurpose::PROBE,
                resume: Some(ResumeRequest {
                    session_id: SessionId::from_bytes([7; 16]),
                    token: [8; 32],
                }),
            }),
            Message::SessionAccept(SessionAccept {
                resume_token: [9; 32],
                resumed: false,
                heartbeat_interval_ms: 2000,
                heartbeat_timeout_ms: 10000,
                resume_ttl_ms: 60000,
                permissions: Permissions::INCOMING_SESSION,
            }),
            Message::SessionClose(SessionClose {
                reason: CloseReason::USER,
                message: "bye".into(),
            }),
            Message::Heartbeat(Heartbeat {
                seq: 42,
                timestamp_micros: u64::MAX,
            }),
            Message::HeartbeatResponse(HeartbeatResponse {
                seq: 42,
                echo_timestamp_micros: 7,
            }),
            Message::Text(Text {
                seq: 1,
                text: "hello\n世界".into(),
            }),
            Message::VideoRequest(VideoRequest {
                display: 0,
                max_width: 1920,
                fps: 30,
                bitrate_kbps: 4000,
                keyframe: true,
            }),
            Message::VideoPacket(VideoPacket {
                width: 1920,
                height: 1080,
                timestamp_us: 123_456,
                keyframe: true,
                data: vec![0, 0, 0, 1, 0x65, 9, 9, 9],
            }),
            Message::VideoStop(VideoStop {}),
            Message::SecurityConfigure(crate::message::SecurityConfigure { lock_on_end: true }),
            Message::SecurityState(crate::message::SecurityState { lock_on_end: true }),
            Message::HostDevicesConfigure(crate::message::HostDevicesConfigure {
                mute_speakers: Some(true),
                virtual_display: None,
                disable_virtual_display: false,
            }),
            Message::HostDevicesState(crate::message::HostDevicesState {
                speakers_muted: true,
                mute_active: true,
                virtual_display: None,
                virtual_display_available: false,
                virtual_display_reason: Some("No signed virtual display driver".into()),
            }),
            Message::DesktopConfigure(crate::message::DesktopConfigure {
                display: 0,
                restore_mode: false,
                mode: Some(crate::message::DesktopMode {
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                }),
                prevent_sleep: true,
            }),
            Message::DesktopState(crate::message::DesktopState {
                display: 0,
                current: crate::message::DesktopMode {
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                },
                supported: vec![crate::message::DesktopMode {
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                }],
                changed: true,
                prevent_sleep: true,
            }),
            Message::ScreenInfo(crate::message::ScreenInfo {
                display: 1,
                displays: vec![
                    crate::message::DisplayDesc {
                        width: 3840,
                        height: 2160,
                        primary: true,
                    },
                    crate::message::DisplayDesc {
                        width: 1920,
                        height: 1080,
                        primary: false,
                    },
                ],
                cursor: crate::input::cursor::TEXT,
            }),
            Message::InputEvents(InputEvents {
                events: vec![
                    crate::input::InputEvent::MouseMove { x: 1, y: 65535 },
                    crate::input::InputEvent::MouseButton {
                        button: 0,
                        down: true,
                    },
                    crate::input::InputEvent::MouseWheel { dx: 0, dy: -120 },
                    crate::input::InputEvent::Key {
                        vk: 0x41,
                        down: true,
                    },
                    crate::input::InputEvent::Text {
                        text: "你好".into(),
                    },
                ],
            }),
            Message::AudioRequest(crate::message::AudioRequest { enabled: true }),
            Message::MicrophoneConfigure(crate::message::MicrophoneCommand::Start {
                output_device: "virtual-cable-id".into(),
            }),
            Message::MicrophoneState(crate::message::MicrophoneState {
                outputs: vec![AudioOutput {
                    id: "virtual-cable-id".into(),
                    name: "Virtual audio cable input".into(),
                }],
                active_output: Some("virtual-cable-id".into()),
                error: None,
            }),
            Message::Clipboard(crate::message::ClipboardData {
                text: "copied 文本\r\nline 2".into(),
            }),
            Message::FileOffer(crate::message::FileOffer {
                name: "报告 final.pdf".into(),
                size: 5_000_000_000,
            }),
            Message::FileChunk(crate::message::FileChunk {
                data: vec![1, 2, 3, 0, 255],
            }),
            Message::FileEnd(crate::message::FileEnd {}),
            Message::FileResult(crate::message::FileResult {
                ok: true,
                message: "saved as 报告 final (2).pdf".into(),
            }),
            Message::Error(ErrorMessage::fatal(
                ErrorCode::NOT_PAIRED,
                "device is not paired",
            )),
            Message::VirtualDisplayInstall,
            Message::VirtualDisplayInstallResult(VirtualDisplayInstallResult {
                ok: true,
                reason: "controlled PC driver installed".into(),
            }),
            Message::HostDisplayConfigure(crate::message::HostDisplayConfigure {
                action: crate::message::HostDisplayAction::OnlyVirtual { enabled: true },
            }),
            Message::HostDisplayState(crate::message::HostDisplayState {
                targets: vec![crate::message::HostDisplayTarget {
                    device: r"\.DISPLAY1".into(),
                    name: "Virtual Display".into(),
                    active: true,
                    is_virtual: true,
                    scale_percent: Some(100),
                    index: Some(0),
                    left: 0,
                    top: 0,
                    width: 1920,
                    height: 1080,
                }],
                only_virtual: true,
                virtual_limit: 4,
            }),
        ]
    }

    #[test]
    fn every_message_round_trips() {
        let session = SessionId::from_bytes([0xAA; 16]);
        let samples = samples();
        // Make sure the sample list covers every implemented type.
        for ty in MessageType::ALL {
            assert!(
                samples.iter().any(|m| m.message_type() == ty),
                "no sample for {ty:?}"
            );
        }
        for message in samples {
            let bytes = encode_frame(session, &message).unwrap();
            let (frame, used) = decode_frame(&bytes).unwrap();
            assert_eq!(used, bytes.len());
            assert_eq!(frame.message, message);
            assert_eq!(frame.session_id(), session);
            assert_eq!(frame.header.version, Version::CURRENT);
            assert!(frame.extensions.is_empty());
        }
    }

    #[test]
    fn round_trip_with_extensions() {
        let exts = vec![
            Extension::trace_id([0xEE; 16]),
            Extension::new(0x0300, vec![1, 2, 3]),
        ];
        for message in samples() {
            let bytes =
                encode_frame_with(Version::CURRENT, SessionId::ZERO, &message, &exts).unwrap();
            let (frame, used) = decode_frame(&bytes).unwrap();
            assert_eq!(used, bytes.len());
            assert_eq!(frame.message, message);
            assert_eq!(frame.extensions, exts);
            assert!(frame.header.flags.contains(FrameFlags::EXTENSIONS));
        }
    }

    #[test]
    fn two_frames_in_one_buffer() {
        let a = encode_frame(SessionId::ZERO, &samples()[0]).unwrap();
        let b = encode_frame(SessionId::ZERO, &samples()[1]).unwrap();
        let mut buf = a.clone();
        buf.extend_from_slice(&b);
        let (first, used) = decode_frame(&buf).unwrap();
        assert_eq!(used, a.len());
        let (second, used2) = decode_frame(&buf[used..]).unwrap();
        assert_eq!(used2, b.len());
        assert_eq!(first.message, samples()[0]);
        assert_eq!(second.message, samples()[1]);
    }

    #[test]
    fn every_truncation_is_rejected() {
        for message in samples() {
            let bytes = encode_frame(SessionId::ZERO, &message).unwrap();
            for cut in 0..bytes.len() {
                assert!(
                    decode_frame(&bytes[..cut]).is_err(),
                    "{} decoded from {cut} of {} bytes",
                    message.name(),
                    bytes.len()
                );
            }
        }
    }

    #[test]
    fn trailing_bytes_inside_payload_are_rejected() {
        let mut bytes = encode_frame(
            SessionId::ZERO,
            &Message::Heartbeat(Heartbeat {
                seq: 1,
                timestamp_micros: 2,
            }),
        )
        .unwrap();
        bytes.push(0);
        let new_len = (bytes.len() - HEADER_LEN) as u32;
        bytes[28..32].copy_from_slice(&new_len.to_be_bytes());
        assert_eq!(
            decode_frame(&bytes).unwrap_err(),
            ProtocolError::TrailingBytes(1)
        );
    }

    #[test]
    fn oversized_length_is_rejected_from_the_header_alone() {
        // Only a header is supplied: the decoder must refuse based on the
        // announced length without needing (or allocating) the payload.
        let header = FrameHeader {
            version: Version::CURRENT,
            message_type: MessageType::Heartbeat.code(),
            flags: FrameFlags::NONE,
            session_id: SessionId::ZERO,
            payload_len: u32::MAX,
        };
        let err = decode_frame(&header.encode()).unwrap_err();
        assert_eq!(
            err,
            ProtocolError::PayloadTooLarge {
                len: u32::MAX.into(),
                max: MAX_SMALL_PAYLOAD.into()
            }
        );
        assert!(check_header(&header).is_err());
    }

    #[test]
    fn no_type_may_exceed_the_global_frame_limit() {
        for ty in MessageType::ALL {
            let header = FrameHeader {
                version: Version::CURRENT,
                message_type: ty.code(),
                flags: FrameFlags::EXTENSIONS,
                session_id: SessionId::ZERO,
                payload_len: 0,
            };
            assert!(max_payload_len(&header).unwrap() <= MAX_FRAME_PAYLOAD);
        }
    }

    #[test]
    fn reserved_and_unknown_types_are_rejected() {
        for raw in [reserved::FILE_REQUEST, 0x7abc] {
            let header = FrameHeader {
                version: Version::CURRENT,
                message_type: raw,
                flags: FrameFlags::NONE,
                session_id: SessionId::ZERO,
                payload_len: 0,
            };
            let err = decode_frame(&header.encode()).unwrap_err();
            assert!(
                matches!(
                    err,
                    ProtocolError::ReservedMessageType(_) | ProtocolError::UnknownMessageType(_)
                ),
                "{err:?}"
            );
        }
    }

    #[test]
    fn oversized_text_is_rejected_on_both_sides() {
        let too_long = Message::Text(Text {
            seq: 1,
            text: "a".repeat(MAX_TEXT_BYTES + 1),
        });
        assert!(matches!(
            encode_frame(SessionId::ZERO, &too_long),
            Err(ProtocolError::FieldTooLong { field: "text", .. })
        ));

        // Hand-craft the same message to prove the decoder checks it too.
        let body = postcard::to_stdvec(&Text {
            seq: 1,
            text: "a".repeat(MAX_TEXT_BYTES + 1),
        })
        .unwrap();
        assert!(matches!(
            Message::decode_body(MessageType::Text, &body),
            Err(ProtocolError::FieldTooLong { field: "text", .. })
        ));

        let max = Message::Text(Text {
            seq: 1,
            text: "a".repeat(MAX_TEXT_BYTES),
        });
        let bytes = encode_frame(SessionId::ZERO, &max).unwrap();
        assert_eq!(decode_frame(&bytes).unwrap().0.message, max);
    }

    #[test]
    fn invalid_fields_are_rejected() {
        let mut hello = client_hello();
        hello.device_name = String::new();
        assert!(Message::ClientHello(hello).validate().is_err());

        let mut hello = client_hello();
        hello.device_name = "evil\nname".into();
        assert!(Message::ClientHello(hello).validate().is_err());

        let mut hello = client_hello();
        hello.device_name = "x".repeat(65);
        assert!(Message::ClientHello(hello).validate().is_err());

        let mut hello = client_hello();
        hello.device_id = DeviceId::ZERO;
        assert!(Message::ClientHello(hello).validate().is_err());

        let mut hello = client_hello();
        hello.min_version = Version::new(1, 5);
        hello.max_version = Version::new(1, 0);
        assert!(Message::ClientHello(hello).validate().is_err());

        let mut hello = server_hello();
        hello.platform = "p".repeat(100);
        assert!(Message::ServerHello(hello).validate().is_err());

        assert!(
            Message::Text(Text {
                seq: 0,
                text: "x".into()
            })
            .validate()
            .is_err()
        );
        assert!(
            Message::PairRequest(PairRequest {
                spake_message: vec![]
            })
            .validate()
            .is_err()
        );
        assert!(
            Message::PairRequest(PairRequest {
                spake_message: vec![0; 65]
            })
            .validate()
            .is_err()
        );
        assert!(
            Message::SessionClose(SessionClose {
                reason: CloseReason::USER,
                message: "a\u{1b}[31m".into()
            })
            .validate()
            .is_err()
        );
        assert!(
            Message::SessionAccept(SessionAccept {
                resume_token: [0; 32],
                resumed: false,
                heartbeat_interval_ms: 5000,
                heartbeat_timeout_ms: 1000,
                resume_ttl_ms: 0,
                permissions: Permissions::NONE,
            })
            .validate()
            .is_err()
        );
    }

    #[test]
    fn invalid_utf8_is_rejected() {
        // Text { seq: 1, text: <2 bytes of invalid UTF-8> }
        let body = [1u8, 2, 0xff, 0xfe];
        assert!(matches!(
            Message::decode_body(MessageType::Text, &body),
            Err(ProtocolError::Malformed(_))
        ));
    }

    #[test]
    fn huge_inner_length_does_not_allocate() {
        // Text with seq = 1 and a string length varint of ~4 GiB but no data.
        let body = [1u8, 0xff, 0xff, 0xff, 0xff, 0x0f];
        assert!(matches!(
            Message::decode_body(MessageType::Text, &body),
            Err(ProtocolError::Malformed(_))
        ));
    }

    /// Deterministic pseudo-random generator (xorshift64*), so the corruption
    /// test below is reproducible without an RNG dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
    }

    #[test]
    fn corrupted_and_random_input_never_panics() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let encoded: Vec<Vec<u8>> = samples()
            .iter()
            .map(|m| encode_frame(SessionId::ZERO, m).unwrap())
            .collect();

        // Bit flips and byte replacements in valid frames.
        for bytes in &encoded {
            for _ in 0..2000 {
                let mut copy = bytes.clone();
                for _ in 0..=(rng.next() % 4) {
                    let idx = (rng.next() as usize) % copy.len();
                    copy[idx] = rng.next() as u8;
                }
                let _ = decode_frame(&copy);
            }
        }

        // Pure noise, with and without a valid magic.
        for round in 0..20_000 {
            let len = (rng.next() % 200) as usize;
            let mut noise: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            if round % 2 == 0 && noise.len() >= 6 {
                noise[..4].copy_from_slice(b"TSRP");
                noise[4] = 1;
                noise[5] = 0;
            }
            let _ = decode_frame(&noise);
        }

        // Noise as the body of every message type.
        for ty in MessageType::ALL {
            for _ in 0..2000 {
                let len = (rng.next() % 96) as usize;
                let noise: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
                let _ = Message::decode_body(ty, &noise);
            }
        }
    }
}
