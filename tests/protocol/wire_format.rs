//! Golden vectors of the TSRP wire format.
//!
//! These bytes are what two devices exchange. If one of these tests fails,
//! the change breaks compatibility with devices running an older build and
//! needs a protocol version bump, not an updated test.

use tsremote_core::{DeviceId, SessionId};
use tsremote_protocol::message::{
    ClientHello, ErrorMessage, Heartbeat, SessionCreate, SessionPurpose, Text,
};
use tsremote_protocol::{
    ALPN, Capabilities, ErrorCode, HEADER_LEN, Message, Version, decode_frame, encode_frame,
    encode_frame_with,
};

fn body(message: &Message) -> Vec<u8> {
    encode_frame(SessionId::ZERO, message).unwrap()[HEADER_LEN..].to_vec()
}

#[test]
fn heartbeat_frame_bytes() {
    let frame = encode_frame_with(
        Version::V1_0,
        SessionId::from_bytes([0x11; 16]),
        &Message::Heartbeat(Heartbeat {
            seq: 1,
            timestamp_micros: 2,
        }),
        &[],
    )
    .unwrap();
    let mut expected = Vec::new();
    expected.extend_from_slice(b"TSRP"); // magic
    expected.extend_from_slice(&[1, 0]); // protocol 1.0
    expected.extend_from_slice(&[0x00, 0x40]); // message type: Heartbeat
    expected.extend_from_slice(&[0, 0]); // flags
    expected.extend_from_slice(&[0, 0]); // reserved
    expected.extend_from_slice(&[0x11; 16]); // session id
    expected.extend_from_slice(&[0, 0, 0, 2]); // payload length
    expected.extend_from_slice(&[1, 2]); // seq, timestamp (varints)
    assert_eq!(frame, expected);
    assert_eq!(decode_frame(&expected).unwrap().1, expected.len());
}

#[test]
fn message_bodies() {
    assert_eq!(
        body(&Message::Text(Text {
            seq: 1,
            text: "hi".into()
        })),
        [1, 2, b'h', b'i']
    );
    assert_eq!(
        body(&Message::SessionCreate(SessionCreate {
            purpose: SessionPurpose::INTERACTIVE,
            resume: None
        })),
        [1, 0]
    );
    assert_eq!(
        body(&Message::Error(ErrorMessage::fatal(
            ErrorCode::NOT_PAIRED,
            "x"
        ))),
        [3, 1, b'x', 1]
    );
    // Values above 127 use multi-byte varints.
    assert_eq!(
        body(&Message::Heartbeat(Heartbeat {
            seq: 300,
            timestamp_micros: 0
        })),
        [0xAC, 0x02, 0]
    );
}

#[test]
fn client_hello_layout_is_frozen() {
    let hello = Message::ClientHello(ClientHello {
        min_version: Version::new(1, 0),
        max_version: Version::new(1, 0),
        device_id: DeviceId::from_bytes([0xAA; 32]),
        device_name: "pc".into(),
        app_version: "0.1.0".into(),
        platform: "windows".into(),
        capabilities: Capabilities::from_bits(7),
        nonce: [0xBB; 32],
    });
    let mut expected = vec![1, 0, 1, 0];
    expected.extend_from_slice(&[0xAA; 32]);
    expected.extend_from_slice(&[2, b'p', b'c']);
    expected.extend_from_slice(&[5, b'0', b'.', b'1', b'.', b'0']);
    expected.push(7);
    expected.extend_from_slice(b"windows");
    expected.push(7);
    expected.extend_from_slice(&[0xBB; 32]);
    assert_eq!(body(&hello), expected);
}

#[test]
fn constants() {
    assert_eq!(ALPN, b"tsrp/1");
    assert_eq!(HEADER_LEN, 32);
    assert_eq!(Version::CURRENT, Version::new(1, 5));
    assert_eq!(tsremote_core::config::DEFAULT_PORT, 49321);
    assert!(Capabilities::current().contains(Capabilities::HOST_DISPLAYS));
    assert_eq!(Capabilities::VIRTUAL_DISPLAY_INSTALL.bits(), 1 << 19);
    assert!(Capabilities::current().contains(Capabilities::TAILNET_AUTH));
    assert!(Capabilities::current().contains(Capabilities::HOST_DEVICES));
    assert_eq!(
        Capabilities::current()
            .without(Capabilities::TAILNET_AUTH)
            .without(Capabilities::HOST_DEVICES)
            .without(Capabilities::VIRTUAL_DISPLAY_INSTALL)
            .without(Capabilities::EXTENDED_DISPLAY_MODES)
            .without(Capabilities::MICROPHONE)
            .without(Capabilities::HOST_DISPLAYS)
            .bits(),
        0b111_1111_0000_0111,
        "TSRP 1.2 adds a microphone capability without changing older bits"
    );
    assert_eq!(
        Capabilities::current()
            .without(Capabilities::TAILNET_AUTH)
            .without(Capabilities::HOST_DEVICES)
            .without(Capabilities::VIRTUAL_DISPLAY_INSTALL)
            .without(Capabilities::EXTENDED_DISPLAY_MODES)
            .without(Capabilities::REMOTE_SECURITY)
            .without(Capabilities::MICROPHONE)
            .without(Capabilities::HOST_DISPLAYS)
            .bits(),
        0b11_1111_0000_0111,
        "the new security capability must preserve every existing capability bit"
    );
}
