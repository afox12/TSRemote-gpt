//! Unreliable datagrams.
//!
//! ```text
//!  0         1         2                 4                       8
//! +---------+---------+-----------------+-----------------------+---------
//! | channel | flags=0 | reserved = 0    | sequence (u32)        | payload
//! +---------+---------+-----------------+-----------------------+---------
//! ```
//!
//! The probe channels measure round-trip time and loss on the datagram path.
//! The audio channel carries the sound of the controlled device: one AAC
//! frame per datagram, numbered by the sequence field, so that a lost
//! datagram costs 21 ms of sound and nothing waits for a retransmission.
//! The video channel number is reserved (pictures travel on a stream).

use crate::error::ProtocolError;
use crate::limits::MAX_DATAGRAM_PAYLOAD;

/// Size of the common datagram header.
pub const DATAGRAM_HEADER_LEN: usize = 8;

/// Datagram channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DatagramChannel {
    /// Probe request; the receiver answers with [`DatagramChannel::ProbeReply`].
    Probe = 0x01,
    /// Echo of a probe: same sequence number and payload.
    ProbeReply = 0x02,
    /// One AAC frame (48 kHz, stereo) of the sharing device's sound.
    Audio = 0x20,
    /// Controller microphone AAC frame, delivered to the selected remote output.
    Microphone = 0x21,
}

/// Channel numbers reserved for later versions.
pub mod reserved_channel {
    pub const VIDEO: u8 = 0x10;
}

impl TryFrom<u8> for DatagramChannel {
    type Error = ProtocolError;

    fn try_from(raw: u8) -> Result<Self, ProtocolError> {
        match raw {
            0x01 => Ok(DatagramChannel::Probe),
            0x02 => Ok(DatagramChannel::ProbeReply),
            0x20 => Ok(DatagramChannel::Audio),
            0x21 => Ok(DatagramChannel::Microphone),
            reserved_channel::VIDEO => Err(ProtocolError::Datagram(
                "channel is reserved for a later version",
            )),
            _ => Err(ProtocolError::Datagram("unknown channel")),
        }
    }
}

/// A decoded datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Datagram {
    pub channel: DatagramChannel,
    pub sequence: u32,
    pub payload: Vec<u8>,
}

impl Datagram {
    /// A probe carrying the sender's timestamp, padded to `size` payload bytes
    /// (clamped to `8..=MAX_DATAGRAM_PAYLOAD`).
    pub fn probe(sequence: u32, timestamp_micros: u64, size: usize) -> Self {
        let size = size.clamp(8, MAX_DATAGRAM_PAYLOAD);
        let mut payload = vec![0u8; size];
        payload[..8].copy_from_slice(&timestamp_micros.to_be_bytes());
        Self {
            channel: DatagramChannel::Probe,
            sequence,
            payload,
        }
    }

    /// One frame of sound. `sequence` counts the frames of a stream.
    pub fn audio(sequence: u32, frame: Vec<u8>) -> Self {
        Self {
            channel: DatagramChannel::Audio,
            sequence,
            payload: frame,
        }
    }

    pub fn microphone(sequence: u32, frame: Vec<u8>) -> Self {
        Self {
            channel: DatagramChannel::Microphone,
            sequence,
            payload: frame,
        }
    }

    /// The reply to this probe.
    pub fn reply(&self) -> Self {
        Self {
            channel: DatagramChannel::ProbeReply,
            sequence: self.sequence,
            payload: self.payload.clone(),
        }
    }

    /// Timestamp stored in a probe or probe reply.
    pub fn probe_timestamp_micros(&self) -> Option<u64> {
        let head: [u8; 8] = self.payload.get(..8)?.try_into().ok()?;
        Some(u64::from_be_bytes(head))
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        if self.payload.len() > MAX_DATAGRAM_PAYLOAD {
            return Err(ProtocolError::PayloadTooLarge {
                len: self.payload.len() as u64,
                max: MAX_DATAGRAM_PAYLOAD as u64,
            });
        }
        let mut out = Vec::with_capacity(DATAGRAM_HEADER_LEN + self.payload.len());
        out.push(self.channel as u8);
        out.extend_from_slice(&[0, 0, 0]);
        out.extend_from_slice(&self.sequence.to_be_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let Some(head) = bytes.get(..DATAGRAM_HEADER_LEN) else {
            return Err(ProtocolError::Truncated {
                needed: DATAGRAM_HEADER_LEN,
                available: bytes.len(),
            });
        };
        let channel = DatagramChannel::try_from(head[0])?;
        if head[1] != 0 {
            return Err(ProtocolError::Datagram("unknown flags"));
        }
        if head[2] != 0 || head[3] != 0 {
            return Err(ProtocolError::Datagram("reserved field is not zero"));
        }
        let sequence = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
        let payload = &bytes[DATAGRAM_HEADER_LEN..];
        if payload.len() > MAX_DATAGRAM_PAYLOAD {
            return Err(ProtocolError::PayloadTooLarge {
                len: payload.len() as u64,
                max: MAX_DATAGRAM_PAYLOAD as u64,
            });
        }
        match channel {
            DatagramChannel::Probe | DatagramChannel::ProbeReply if payload.len() < 8 => {
                return Err(ProtocolError::Datagram(
                    "probe payload shorter than 8 bytes",
                ));
            }
            DatagramChannel::Audio | DatagramChannel::Microphone if payload.is_empty() => {
                return Err(ProtocolError::Datagram("empty audio frame"));
            }
            _ => {}
        }
        Ok(Self {
            channel,
            sequence,
            payload: payload.to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_round_trip() {
        let probe = Datagram::probe(7, 123_456_789, 64);
        let bytes = probe.encode().unwrap();
        assert_eq!(bytes.len(), DATAGRAM_HEADER_LEN + 64);
        let decoded = Datagram::decode(&bytes).unwrap();
        assert_eq!(decoded, probe);
        assert_eq!(decoded.probe_timestamp_micros(), Some(123_456_789));

        let reply = decoded.reply();
        assert_eq!(reply.channel, DatagramChannel::ProbeReply);
        assert_eq!(reply.sequence, 7);
        assert_eq!(Datagram::decode(&reply.encode().unwrap()).unwrap(), reply);
    }

    #[test]
    fn audio_round_trip() {
        let frame = Datagram::audio(41, vec![0x21, 0x10, 0x04, 0x60]);
        let bytes = frame.encode().unwrap();
        assert_eq!(bytes[..8], [0x20, 0, 0, 0, 0, 0, 0, 41]);
        assert_eq!(Datagram::decode(&bytes).unwrap(), frame);
        // A frame may be shorter than a probe, but not empty.
        assert!(Datagram::decode(&bytes[..9]).is_ok());
        assert!(Datagram::decode(&bytes[..8]).is_err());
        // Frames that do not fit a datagram are refused when sending.
        assert!(
            Datagram::audio(1, vec![0; MAX_DATAGRAM_PAYLOAD + 1])
                .encode()
                .is_err()
        );
    }

    #[test]
    fn microphone_has_a_separate_channel_and_strict_packet_limit() {
        let frame = Datagram::microphone(9, vec![1, 2, 3]);
        let bytes = frame.encode().unwrap();
        assert_eq!(bytes[0], 0x21);
        assert_eq!(Datagram::decode(&bytes).unwrap(), frame);
        assert!(Datagram::decode(&bytes[..8]).is_err());
        assert!(
            Datagram::microphone(1, vec![0; MAX_DATAGRAM_PAYLOAD + 1])
                .encode()
                .is_err()
        );
    }

    #[test]
    fn probe_size_is_clamped() {
        assert_eq!(Datagram::probe(0, 0, 0).payload.len(), 8);
        assert_eq!(
            Datagram::probe(0, 0, 1 << 20).payload.len(),
            MAX_DATAGRAM_PAYLOAD
        );
    }

    #[test]
    fn malformed_datagrams_are_rejected() {
        assert!(matches!(
            Datagram::decode(&[1, 0, 0]),
            Err(ProtocolError::Truncated { .. })
        ));
        let good = Datagram::probe(1, 2, 16).encode().unwrap();

        let mut bad = good.clone();
        bad[0] = 0x7f;
        assert!(Datagram::decode(&bad).is_err());

        let mut bad = good.clone();
        bad[0] = reserved_channel::VIDEO;
        assert!(Datagram::decode(&bad).is_err());

        let mut bad = good.clone();
        bad[1] = 1;
        assert!(Datagram::decode(&bad).is_err());

        let mut bad = good.clone();
        bad[3] = 1;
        assert!(Datagram::decode(&bad).is_err());

        // Header only: payload too short for a probe.
        assert!(Datagram::decode(&good[..DATAGRAM_HEADER_LEN + 4]).is_err());

        let mut big = good;
        big.resize(DATAGRAM_HEADER_LEN + MAX_DATAGRAM_PAYLOAD + 1, 0);
        assert!(matches!(
            Datagram::decode(&big),
            Err(ProtocolError::PayloadTooLarge { .. })
        ));
    }

    #[test]
    fn oversized_payload_cannot_be_encoded() {
        let dgram = Datagram {
            channel: DatagramChannel::Probe,
            sequence: 0,
            payload: vec![0; MAX_DATAGRAM_PAYLOAD + 1],
        };
        assert!(dgram.encode().is_err());
    }
}
