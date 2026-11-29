//! Pictures on the local pipes.
//!
//! The pipes carry JSON, so the encoded picture travels as base64 text. At
//! the bit rates used for a remote desktop that costs little.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tsremote_protocol::message::VideoPacket;

/// Pictures and dependency gaps delivered to a local viewer.
#[derive(Debug)]
pub enum VideoDelivery {
    Picture(u64, VideoFrameMsg),
    Recover(u64),
}

const VIDEO_QUEUE_LIMIT: usize = 8;
const VIDEO_QUEUE_AGE: Duration = Duration::from_millis(120);

#[derive(Default)]
struct VideoQueue {
    pending: VecDeque<(Instant, VideoDelivery)>,
    waiting_for_keyframe: Option<u64>,
    closed: bool,
}

impl VideoQueue {
    fn recover(&mut self, local_id: u64, now: Instant) {
        self.pending.clear();
        self.pending
            .push_back((now, VideoDelivery::Recover(local_id)));
        self.waiting_for_keyframe = Some(local_id);
    }

    fn push(&mut self, local_id: u64, frame: VideoFrameMsg, now: Instant) {
        if self.waiting_for_keyframe.is_some_and(|id| id != local_id) {
            self.pending.clear();
            self.waiting_for_keyframe = None;
        }
        if self.pending.len() >= VIDEO_QUEUE_LIMIT
            || self
                .pending
                .front()
                .is_some_and(|(at, _)| now.duration_since(*at) > VIDEO_QUEUE_AGE)
        {
            self.recover(local_id, now);
        }
        if self.waiting_for_keyframe == Some(local_id) {
            if !frame.keyframe {
                return;
            }
            self.waiting_for_keyframe = None;
        }
        self.pending
            .push_back((now, VideoDelivery::Picture(local_id, frame)));
    }

    fn pop(&mut self, now: Instant) -> Option<VideoDelivery> {
        if self.pending.len() > 1
            && let Some((at, VideoDelivery::Picture(local_id, _))) = self.pending.front()
            && now.duration_since(*at) > VIDEO_QUEUE_AGE
        {
            self.recover(*local_id, now);
        }
        self.pending.pop_front().map(|(_, delivery)| delivery)
    }
}

struct VideoMailbox {
    queue: Mutex<VideoQueue>,
    wake: Notify,
}

pub(crate) struct VideoSender(Arc<VideoMailbox>);

/// A bounded inbox. A stalled GUI cannot retain seconds of encoded video or
/// block the pipe reader that handles RPC replies and input acknowledgements.
pub struct VideoReceiver(Arc<VideoMailbox>);

pub(crate) fn video_channel() -> (VideoSender, VideoReceiver) {
    let shared = Arc::new(VideoMailbox {
        queue: Mutex::new(VideoQueue::default()),
        wake: Notify::new(),
    });
    (VideoSender(shared.clone()), VideoReceiver(shared))
}

impl VideoSender {
    pub fn send(&self, local_id: u64, frame: VideoFrameMsg) {
        self.0.queue.lock().unwrap_or_else(|p| p.into_inner()).push(
            local_id,
            frame,
            Instant::now(),
        );
        self.0.wake.notify_one();
    }
}

impl Drop for VideoSender {
    fn drop(&mut self) {
        self.0
            .queue
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .closed = true;
        self.0.wake.notify_one();
    }
}

impl VideoReceiver {
    pub fn try_recv(&mut self) -> Result<VideoDelivery, tokio::sync::mpsc::error::TryRecvError> {
        let mut queue = self.0.queue.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(delivery) = queue.pop(Instant::now()) {
            return Ok(delivery);
        }
        Err(if queue.closed {
            tokio::sync::mpsc::error::TryRecvError::Disconnected
        } else {
            tokio::sync::mpsc::error::TryRecvError::Empty
        })
    }

    pub async fn recv(&mut self) -> Option<VideoDelivery> {
        loop {
            let wake = self.0.wake.notified();
            {
                let mut queue = self.0.queue.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(delivery) = queue.pop(Instant::now()) {
                    return Some(delivery);
                }
                if queue.closed {
                    return None;
                }
            }
            wake.await;
        }
    }
}

pub(crate) mod b64 {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserializer, Serializer, de::Visitor};

    pub fn serialize<S: Serializer>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(data))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        struct Base64Visitor;
        impl<'de> Visitor<'de> for Base64Visitor {
            type Value = Vec<u8>;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a base64 string")
            }
            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Vec<u8>, E> {
                STANDARD.decode(text.as_bytes()).map_err(E::custom)
            }
        }
        // serde_json can lend its input string directly to this visitor. Avoid
        // allocating a second base64 string for every picture on both pipes.
        deserializer.deserialize_str(Base64Visitor)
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

    fn picture(timestamp_us: u64, keyframe: bool) -> VideoFrameMsg {
        VideoFrameMsg {
            width: 128,
            height: 96,
            timestamp_us,
            keyframe,
            data: vec![0; 16],
        }
    }

    #[test]
    fn stalled_viewer_discards_the_dependency_chain_and_waits_for_an_idr() {
        let mut queue = VideoQueue::default();
        let now = Instant::now();
        for timestamp in 0..10_000 {
            queue.push(7, picture(timestamp, false), now);
        }
        assert_eq!(queue.pending.len(), 1);
        assert!(matches!(queue.pop(now), Some(VideoDelivery::Recover(7))));
        queue.push(7, picture(10_001, false), now);
        assert!(queue.pop(now).is_none());
        queue.push(7, picture(10_002, true), now);
        assert!(matches!(
            queue.pop(now),
            Some(VideoDelivery::Picture(
                7,
                VideoFrameMsg { keyframe: true, .. }
            ))
        ));
    }

    #[test]
    fn superseded_video_expires_but_a_lone_static_picture_remains_visible() {
        let mut queue = VideoQueue::default();
        let now = Instant::now();
        queue.push(7, picture(1, true), now);
        assert!(matches!(
            queue.pop(now + Duration::from_secs(1)),
            Some(VideoDelivery::Picture(7, _))
        ));
        queue.push(7, picture(2, true), now);
        queue.push(7, picture(3, false), now);
        assert!(matches!(
            queue.pop(now + VIDEO_QUEUE_AGE + Duration::from_millis(1)),
            Some(VideoDelivery::Recover(7))
        ));
        queue.push(7, picture(4, false), now + Duration::from_secs(1));
        assert!(queue.pop(now + Duration::from_secs(1)).is_none());
    }

    #[tokio::test]
    async fn video_receiver_wakes_and_finishes_after_the_pipe_closes() {
        let (sender, mut receiver) = video_channel();
        sender.send(7, picture(1, true));
        assert!(matches!(
            receiver.recv().await,
            Some(VideoDelivery::Picture(7, _))
        ));
        drop(sender);
        assert!(receiver.recv().await.is_none());
    }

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
