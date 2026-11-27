//! Pictures on the local pipes.
//!
//! The pipes carry JSON, so the encoded picture travels as base64 text. At
//! the bit rates used for a remote desktop that costs little.

use serde::{Deserialize, Serialize};
use tsremote_protocol::message::VideoPacket;

pub(crate) mod b64 {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(data))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD
            .decode(text.as_bytes())
            .map_err(serde::de::Error::custom)
    }
}

/// One encoded picture (H.264 Annex B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoFrameMsg {
    pub width: u16,
    pub height: u16,
    pub timestamp_us: u64,
    pub keyframe: bool,
    #[serde(with = "b64")]
    pub data: Vec<u8>,
}

impl From<VideoPacket> for VideoFrameMsg {
    fn from(p: VideoPacket) -> Self {
        Self {
            width: p.width,
            height: p.height,
            timestamp_us: p.timestamp_us,
            keyframe: p.keyframe,
            data: p.data,
        }
    }
}

impl From<&VideoPacket> for VideoFrameMsg {
    fn from(p: &VideoPacket) -> Self {
        p.clone().into()
    }
}

impl From<VideoFrameMsg> for VideoPacket {
    fn from(m: VideoFrameMsg) -> Self {
        Self {
            width: m.width,
            height: m.height,
            timestamp_us: m.timestamp_us,
            keyframe: m.keyframe,
            data: m.data,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_round_trip_as_base64() {
        let frame = VideoFrameMsg {
            width: 1920,
            height: 1080,
            timestamp_us: 42,
            keyframe: true,
            data: (0..=255u8).collect(),
        };
        let json = serde_json::to_string(&frame).unwrap();
        assert!(json.contains("\"data\":\"AAECAwQF"), "{json}");
        assert_eq!(serde_json::from_str::<VideoFrameMsg>(&json).unwrap(), frame);
        assert!(serde_json::from_str::<VideoFrameMsg>(&json.replace("AAEC", "!!!!")).is_err());
        let packet: VideoPacket = frame.clone().into();
        assert_eq!(VideoFrameMsg::from(packet), frame);
    }
}
