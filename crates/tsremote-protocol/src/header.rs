//! Fixed-size frame header.
//!
//! ```text
//!  0               4       5       6               8
//! +---------------+-------+-------+---------------+
//! | magic "TSRP"  | major | minor | message type  |
//! +---------------+-------+-------+---------------+
//! | flags         | reserved (0)  | session id ...            (16 bytes)
//! +---------------+---------------+-------------------------------------+
//! | ... session id                                | payload length (u32)|
//! +-----------------------------------------------+---------------------+
//!  8      10      12                              28                   32
//! ```
//!
//! All integers are big-endian. The session id is all-zero until a session
//! has been established.

use tsremote_core::SessionId;

use crate::MAGIC;
use crate::error::ProtocolError;
use crate::version::Version;

/// Size of the frame header in bytes.
pub const HEADER_LEN: usize = 32;

/// Header flag bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameFlags(u16);

impl FrameFlags {
    /// No flags.
    pub const NONE: FrameFlags = FrameFlags(0);

    /// The payload starts with an extension block.
    pub const EXTENSIONS: FrameFlags = FrameFlags(0x0001);

    /// All flag bits defined by this protocol version.
    const KNOWN: u16 = 0x0001;

    /// Parses flag bits, rejecting unknown ones.
    pub fn from_bits(bits: u16) -> Result<Self, ProtocolError> {
        if bits & !Self::KNOWN != 0 {
            return Err(ProtocolError::UnknownFlags(bits));
        }
        Ok(Self(bits))
    }

    pub const fn bits(self) -> u16 {
        self.0
    }

    pub const fn contains(self, other: FrameFlags) -> bool {
        self.0 & other.0 == other.0
    }
}

/// Decoded frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub version: Version,
    /// Raw message type; interpreted by [`crate::MessageType`].
    pub message_type: u16,
    pub flags: FrameFlags,
    pub session_id: SessionId,
    pub payload_len: u32,
}

impl FrameHeader {
    /// Serialises the header.
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = self.version.major;
        out[5] = self.version.minor;
        out[6..8].copy_from_slice(&self.message_type.to_be_bytes());
        out[8..10].copy_from_slice(&self.flags.bits().to_be_bytes());
        // out[10..12] is reserved and stays zero.
        out[12..28].copy_from_slice(self.session_id.as_bytes());
        out[28..32].copy_from_slice(&self.payload_len.to_be_bytes());
        out
    }

    /// Parses and validates a header.
    ///
    /// The payload length is *not* checked here; use
    /// [`FrameHeader::check_payload_len`] with the limit of the channel the
    /// frame arrived on before reading or allocating the payload.
    pub fn decode(bytes: &[u8; HEADER_LEN]) -> Result<Self, ProtocolError> {
        let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
        if magic != MAGIC {
            return Err(ProtocolError::BadMagic(magic));
        }
        let version = Version::new(bytes[4], bytes[5]);
        if !version.is_supported() {
            return Err(ProtocolError::UnsupportedVersion {
                major: version.major,
                minor: version.minor,
            });
        }
        let message_type = u16::from_be_bytes([bytes[6], bytes[7]]);
        let flags = FrameFlags::from_bits(u16::from_be_bytes([bytes[8], bytes[9]]))?;
        if bytes[10] != 0 || bytes[11] != 0 {
            return Err(ProtocolError::NonZeroReserved);
        }
        let mut session = [0u8; 16];
        session.copy_from_slice(&bytes[12..28]);
        let payload_len = u32::from_be_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]);
        Ok(Self {
            version,
            message_type,
            flags,
            session_id: SessionId::from_bytes(session),
            payload_len,
        })
    }

    /// Parses a header from the start of `bytes`.
    pub fn decode_slice(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let head: &[u8; HEADER_LEN] = bytes
            .get(..HEADER_LEN)
            .and_then(|s| s.try_into().ok())
            .ok_or(ProtocolError::Truncated {
                needed: HEADER_LEN,
                available: bytes.len(),
            })?;
        Self::decode(head)
    }

    /// Verifies that the announced payload length does not exceed `max`.
    pub fn check_payload_len(&self, max: u32) -> Result<(), ProtocolError> {
        if self.payload_len > max {
            return Err(ProtocolError::PayloadTooLarge {
                len: self.payload_len.into(),
                max: max.into(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> FrameHeader {
        FrameHeader {
            // Keep the stable TSRP 1.0 header fixture when CURRENT advances.
            version: Version::V1_0,
            message_type: 0x0020,
            flags: FrameFlags::EXTENSIONS,
            session_id: SessionId::from_bytes([7; 16]),
            payload_len: 0x0102_0304,
        }
    }

    #[test]
    fn round_trip() {
        let header = sample();
        let bytes = header.encode();
        assert_eq!(&bytes[..4], b"TSRP");
        assert_eq!(FrameHeader::decode(&bytes).unwrap(), header);
    }

    #[test]
    fn layout_is_stable() {
        let bytes = sample().encode();
        assert_eq!(bytes[4..6], [1, 0]);
        assert_eq!(bytes[6..8], [0x00, 0x20]);
        assert_eq!(bytes[8..10], [0x00, 0x01]);
        assert_eq!(bytes[10..12], [0, 0]);
        assert_eq!(bytes[12..28], [7; 16]);
        assert_eq!(bytes[28..32], [1, 2, 3, 4]);
    }

    #[test]
    fn rejects_bad_magic() {
        let mut bytes = sample().encode();
        bytes[0] = b'X';
        assert!(matches!(
            FrameHeader::decode(&bytes),
            Err(ProtocolError::BadMagic(_))
        ));
    }

    #[test]
    fn rejects_unsupported_version() {
        let mut bytes = sample().encode();
        bytes[4] = 2;
        assert_eq!(
            FrameHeader::decode(&bytes),
            Err(ProtocolError::UnsupportedVersion { major: 2, minor: 0 })
        );
        bytes[4] = 0;
        assert!(matches!(
            FrameHeader::decode(&bytes),
            Err(ProtocolError::UnsupportedVersion { .. })
        ));
    }

    #[test]
    fn accepts_newer_minor_version() {
        let mut bytes = sample().encode();
        bytes[5] = 7;
        assert_eq!(
            FrameHeader::decode(&bytes).unwrap().version,
            Version::new(1, 7)
        );
    }

    #[test]
    fn rejects_unknown_flags_and_reserved_bits() {
        let mut bytes = sample().encode();
        bytes[8] = 0x80;
        assert!(matches!(
            FrameHeader::decode(&bytes),
            Err(ProtocolError::UnknownFlags(_))
        ));

        let mut bytes = sample().encode();
        bytes[11] = 1;
        assert_eq!(
            FrameHeader::decode(&bytes),
            Err(ProtocolError::NonZeroReserved)
        );
    }

    #[test]
    fn payload_length_limit() {
        let header = sample();
        assert!(header.check_payload_len(u32::MAX).is_ok());
        assert_eq!(
            header.check_payload_len(1024),
            Err(ProtocolError::PayloadTooLarge {
                len: 0x0102_0304,
                max: 1024
            })
        );
    }

    #[test]
    fn short_slice_is_truncated() {
        assert_eq!(
            FrameHeader::decode_slice(&[0u8; 10]),
            Err(ProtocolError::Truncated {
                needed: HEADER_LEN,
                available: 10
            })
        );
    }
}
