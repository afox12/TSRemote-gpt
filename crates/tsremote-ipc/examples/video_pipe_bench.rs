//! Local Windows named-pipe throughput, including JSON/base64 serialization.
//! The legacy implementation is embedded so both paths run in the same build.
//! cargo run --release -p tsremote-ipc --example video_pipe_bench -- 1048576 40
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeClient, NamedPipeServer};
use tsremote_ipc::{MessageReader, MessageWriter, VideoFrameMsg, control::ServerMessage};
use tsremote_platform::pipe::{self, PipeAccess, PipeListener};
use tsremote_platform::security::current_user_sid;

mod legacy_base64 {
    use base64::{Engine, engine::general_purpose::STANDARD};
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

#[derive(Serialize, Deserialize)]
struct LegacyFrame {
    width: u16,
    height: u16,
    timestamp_us: u64,
    keyframe: bool,
    #[serde(with = "legacy_base64")]
    data: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
enum LegacyMessage {
    Video { local_id: u64, frame: LegacyFrame },
}

struct LegacyReader<R> {
    inner: R,
    buffer: Vec<u8>,
    scanned: usize,
}

impl<R: AsyncRead + Unpin> LegacyReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            buffer: Vec::new(),
            scanned: 0,
        }
    }

    async fn read<T: DeserializeOwned>(&mut self) -> T {
        loop {
            if let Some(offset) = self.buffer[self.scanned..]
                .iter()
                .position(|byte| *byte == b'\n')
            {
                let end = self.scanned + offset;
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                self.scanned = 0;
                return serde_json::from_slice(&line[..line.len() - 1]).unwrap();
            }
            self.scanned = self.buffer.len();
            assert!(self.buffer.len() <= tsremote_ipc::codec::MAX_MESSAGE_BYTES);
            let mut chunk = [0u8; 8192];
            let read = self.inner.read(&mut chunk).await.unwrap();
            assert_ne!(read, 0, "pipe ended mid-message");
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }
}

async fn legacy_write<W: AsyncWrite + Unpin, T: Serialize>(writer: &mut W, frame: &T) {
    let mut bytes = serde_json::to_vec(frame).unwrap();
    assert!(bytes.len() <= tsremote_ipc::codec::MAX_MESSAGE_BYTES);
    bytes.push(b'\n');
    writer.write_all(&bytes).await.unwrap();
    writer.flush().await.unwrap();
}

async fn connected_pair() -> (NamedPipeClient, NamedPipeServer) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = format!(
        r"\\.\pipe\tsremote-video-bench-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let access = PipeAccess::User(current_user_sid().unwrap());
    let mut listener = PipeListener::new(&name, &access, 1).unwrap();
    let server = listener.create().unwrap();
    let (client, connected) = tokio::join!(
        pipe::connect(&name, Duration::from_secs(2)),
        server.connect()
    );
    connected.unwrap();
    (client.unwrap(), server)
}

async fn measure(data: &[u8], count: usize, legacy: bool) -> Duration {
    let (client, mut server) = connected_pair().await;
    let sample = VideoFrameMsg {
        width: 3840,
        height: 2160,
        timestamp_us: 123_456,
        keyframe: true,
        data: data.to_vec(),
    };
    let legacy_frame = LegacyFrame {
        width: sample.width,
        height: sample.height,
        timestamp_us: sample.timestamp_us,
        keyframe: sample.keyframe,
        data: data.to_vec(),
    };
    let sample = ServerMessage::Video {
        local_id: 7,
        frame: sample,
    };
    let legacy_sample = LegacyMessage::Video {
        local_id: 7,
        frame: legacy_frame,
    };
    assert_eq!(
        serde_json::to_vec(&sample).unwrap(),
        serde_json::to_vec(&legacy_sample).unwrap(),
        "benchmark must compare the same wire format"
    );
    let started = Instant::now();
    let producer = tokio::spawn(async move {
        if legacy {
            for _ in 0..count {
                legacy_write(&mut server, &legacy_sample).await;
            }
        } else {
            let mut writer = MessageWriter::new(server);
            for _ in 0..count {
                writer.write(&sample).await.unwrap();
            }
        }
    });
    if legacy {
        let mut reader = LegacyReader::new(client);
        for _ in 0..count {
            let LegacyMessage::Video { local_id, frame } = reader.read().await;
            assert_eq!(local_id, 7);
            assert_eq!(frame.data, data);
        }
    } else {
        let mut reader = MessageReader::new(client);
        for _ in 0..count {
            let ServerMessage::Video { local_id, frame } = reader.read().await.unwrap() else {
                panic!("unexpected message");
            };
            assert_eq!(local_id, 7);
            assert_eq!(frame.data, data);
        }
    }
    producer.await.unwrap();
    started.elapsed()
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let args = std::env::args().collect::<Vec<_>>();
    let size = args
        .get(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(1024 * 1024usize);
    let count = args
        .get(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(40usize);
    assert!(size > 0 && size <= 8 * 1024 * 1024 && count > 0);
    let data = (0..size)
        .map(|index| (index.wrapping_mul(113) ^ (index >> 9)) as u8)
        .collect::<Vec<_>>();
    // Warm both paths and alternate order to limit startup/order effects.
    let _ = measure(&data, 4, true).await;
    let _ = measure(&data, 4, false).await;
    let (mut old, mut new) = (Vec::new(), Vec::new());
    for round in 0..3 {
        for legacy in if round % 2 == 0 {
            [true, false]
        } else {
            [false, true]
        } {
            let elapsed = measure(&data, count, legacy).await;
            let seconds = elapsed.as_secs_f64();
            println!(
                "path={} round={} frames={count} payload_bytes={size} wall_s={seconds:.4} payload_MB_s={:.2} mean_ms_per_frame={:.3}",
                if legacy { "legacy" } else { "current" },
                round + 1,
                (size * count) as f64 / seconds / 1_000_000.0,
                seconds * 1000.0 / count as f64
            );
            if legacy {
                old.push(elapsed);
            } else {
                new.push(elapsed);
            }
        }
    }
    old.sort();
    new.sort();
    println!(
        "median_speedup={:.3}x legacy_ms_per_frame={:.3} current_ms_per_frame={:.3}; wire_compatible=true real_windows_pipe=true kernel_buffer_KiB=64",
        old[1].as_secs_f64() / new[1].as_secs_f64(),
        old[1].as_secs_f64() * 1000.0 / count as f64,
        new[1].as_secs_f64() * 1000.0 / count as f64
    );
}
