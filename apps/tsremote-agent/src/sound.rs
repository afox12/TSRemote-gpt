//! Sharing the sound of this desktop: loopback capture and AAC encoding on a
//! thread of its own, like the screen.

use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use tokio::sync::mpsc as async_mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tsremote_audio::{CHANNELS, LoopbackCapture, SAMPLE_RATE, is_silent};
use tsremote_codec::aac::AacEncoder;
use tsremote_ipc::agent::AgentMessage;
use tsremote_protocol::limits::MAX_DATAGRAM_PAYLOAD;

/// Bit rate of the sound, in bits per second.
const BITRATE: u32 = 128_000;
/// How often the capture buffer is emptied.
const POLL: Duration = Duration::from_millis(10);
/// Silence longer than this is not sent (samples per channel).
const SILENCE_LIMIT: usize = SAMPLE_RATE as usize / 2;

enum Ended {
    Stopped,
    Exiting,
}

/// Handle of the sound thread.
pub(crate) struct SoundShare {
    orders: mpsc::Sender<bool>,
}

impl SoundShare {
    /// Starts the (idle) sound thread. Encoded frames go to `frames`; a
    /// frame that finds the queue full is dropped. The thread ends when the
    /// handle is dropped.
    pub(crate) fn spawn(frames: async_mpsc::Sender<AgentMessage>) -> std::io::Result<Self> {
        let (orders, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("tsremote-sound".into())
            .spawn(move || run(&receiver, &frames))?;
        Ok(Self { orders })
    }

    pub(crate) fn start(&self) {
        let _ = self.orders.send(true);
    }

    pub(crate) fn stop(&self) {
        let _ = self.orders.send(false);
    }
}

fn run(orders: &mpsc::Receiver<bool>, frames: &async_mpsc::Sender<AgentMessage>) {
    loop {
        match orders.recv() {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => return,
        }
        tracing::info!("sound sharing started");
        match share(orders, frames) {
            Ok(Ended::Stopped) => tracing::info!("sound sharing stopped"),
            Ok(Ended::Exiting) => return,
            // No sound device, or the codec is missing: the screen is
            // shared without sound.
            Err(reason) => tracing::warn!(%reason, "the sound cannot be shared"),
        }
    }
}

fn share(
    orders: &mpsc::Receiver<bool>,
    frames: &async_mpsc::Sender<AgentMessage>,
) -> Result<Ended, String> {
    let mut capture = LoopbackCapture::new().map_err(|e| e.to_string())?;
    let mut encoder = AacEncoder::new(BITRATE).map_err(|e| e.to_string())?;
    let mut pcm = Vec::new();
    let mut silent_for = 0usize;
    let mut sent = 0u64;
    loop {
        loop {
            match orders.try_recv() {
                Ok(true) => {}
                Ok(false) => return Ok(Ended::Stopped),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(Ended::Exiting),
            }
        }
        std::thread::sleep(POLL);
        pcm.clear();
        if capture.read(&mut pcm).map_err(|e| e.to_string())? == 0 {
            continue;
        }
        // A quiet computer sends nothing. The first half second of silence
        // still goes out, so that a sound can fade away.
        if is_silent(&pcm) {
            silent_for += pcm.len() / CHANNELS;
            if silent_for > SILENCE_LIMIT {
                continue;
            }
        } else {
            silent_for = 0;
        }
        for data in encoder.encode(&pcm).map_err(|e| e.to_string())? {
            if data.len() > MAX_DATAGRAM_PAYLOAD {
                continue;
            }
            match frames.try_send(AgentMessage::Audio { data }) {
                Ok(()) => {
                    sent += 1;
                    if sent == 1 {
                        tracing::info!("first sound frame sent");
                    }
                }
                // The pipe is busy: late sound is worse than a gap.
                Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Closed(_)) => return Ok(Ended::Exiting),
            }
        }
    }
}
